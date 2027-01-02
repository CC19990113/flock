use crate::FlockStore;
use flock_core::{
    FlockError, Goal, GoalCallbackMode, GoalDetail, GoalEvent, GoalStatus, GoalTask,
    GoalTaskStatus, Result, Room,
};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

mod requests;

const GOAL_COLUMNS: &str = "id, title, description, acceptance, workspace_path, canonical_workspace, origin_peer, origin_session, room_id, status, callback_mode, lease_timeout_secs, created_at, updated_at, parent_goal_id, parent_task_id, root_goal_id, depth";
const GOAL_TASK_COLUMNS: &str = "id, goal_id, key, title, instruction, assignee_peer, blocked_by_json, lock_key, verify_cmd, status, summary, question, pending_answer, verify_output, worker_session_id, dispatch_message_id, delivery_id, attempt, retry_count, started_at, lease_expires_at, created_at, updated_at, completion_source, approved_by, workspace_path, projection_json, model, loop_json";
const GOAL_EVENT_COLUMNS: &str = "id, goal_id, task_id, kind, detail, created_at";

fn row_to_goal(row: &rusqlite::Row<'_>) -> rusqlite::Result<Goal> {
    let status_raw: String = row.get(9)?;
    let cb_raw: String = row.get(10)?;
    let lease_secs: i64 = row.get(11)?;
    let depth_i64: i64 = row.get(17)?;
    Ok(Goal {
        id: row.get(0)?,
        title: row.get(1)?,
        description: row.get(2)?,
        acceptance: row.get(3)?,
        workspace_path: row.get(4)?,
        canonical_workspace: row.get(5)?,
        origin_peer: row.get(6)?,
        origin_session: row.get(7)?,
        room_id: row.get(8)?,
        status: GoalStatus::parse_str(&status_raw).unwrap_or(GoalStatus::Active),
        callback_mode: GoalCallbackMode::parse_str(&cb_raw).unwrap_or(GoalCallbackMode::Notify),
        lease_timeout_secs: lease_secs.max(60) as u64,
        parent_goal_id: row.get(14)?,
        parent_task_id: row.get(15)?,
        root_goal_id: row.get(16)?,
        depth: depth_i64.max(0) as u32,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

fn row_to_goal_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<GoalTask> {
    let blocked_raw: String = row.get(6)?;
    let status_raw: String = row.get(9)?;
    let blocked_by: Vec<String> = serde_json::from_str(&blocked_raw).unwrap_or_default();
    let attempt_i64: i64 = row.get(17)?;
    let retry_i64: i64 = row.get(18)?;
    let projection_raw: Option<String> = row.get(26)?;
    let projection = projection_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<flock_core::ProjectionRef>(s).ok());
    Ok(GoalTask {
        loop_state: row.get::<_, Option<String>>(28)?.map(|json| {
            serde_json::from_str(&json).map_err(|err| rusqlite::Error::FromSqlConversionFailure(
                28, rusqlite::types::Type::Text, Box::new(err),
            ))
        }).transpose()?,
        id: row.get(0)?,
        goal_id: row.get(1)?,
        key: row.get(2)?,
        title: row.get(3)?,
        instruction: row.get(4)?,
        assignee_peer: row.get(5)?,
        blocked_by,
        workspace_path: row.get(25)?,
        projection,
        lock_key: row.get(7)?,
        blocked_by_lock_holder: None,
        verify_cmd: row.get(8)?,
        model: row.get(27)?,
        status: GoalTaskStatus::parse_str(&status_raw).unwrap_or(GoalTaskStatus::Pending),
        completion_source: row.get(23)?,
        approved_by: row.get(24)?,
        summary: row.get(10)?,
        question: row.get(11)?,
        pending_answer: row.get(12)?,
        verify_output: row.get(13)?,
        worker_session_id: row.get(14)?,
        dispatch_message_id: row.get(15)?,
        delivery_id: row.get(16)?,
        attempt: attempt_i64.max(0) as u32,
        retry_count: retry_i64.max(0) as u32,
        started_at: row.get(19)?,
        lease_expires_at: row.get(20)?,
        created_at: row.get(21)?,
        updated_at: row.get(22)?,
    })
}

fn row_to_goal_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<GoalEvent> {
    Ok(GoalEvent {
        id: row.get(0)?,
        goal_id: row.get(1)?,
        task_id: row.get(2)?,
        kind: row.get(3)?,
        detail: row.get(4)?,
        created_at: row.get(5)?,
    })
}

fn load_goal_conn(conn: &Connection, goal_id: &str) -> Result<Option<Goal>> {
    let sql = format!("SELECT {GOAL_COLUMNS} FROM goals WHERE id = ?1");
    conn.query_row(&sql, params![goal_id], row_to_goal)
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
}

fn load_goal_tasks_conn(conn: &Connection, goal_id: &str) -> Result<Vec<GoalTask>> {
    let sql = format!(
        "SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE goal_id = ?1 ORDER BY created_at ASC, rowid ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(params![goal_id], row_to_goal_task)
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
    }
    Ok(out)
}

fn load_goal_events_conn(conn: &Connection, goal_id: &str, limit: usize) -> Result<Vec<GoalEvent>> {
    let sql = format!(
        "SELECT {GOAL_EVENT_COLUMNS} FROM goal_events WHERE goal_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT ?2"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map(params![goal_id, limit as i64], row_to_goal_event)
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
    }
    Ok(out)
}

fn load_active_locks_map_conn(conn: &Connection) -> Result<HashMap<String, (String, String)>> {
    let mut stmt = conn
        .prepare("SELECT lock_key, goal_id, task_id FROM goal_locks")
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    let mut map = HashMap::new();
    for r in rows {
        let (lk, gid, tid) = r.map_err(|e| FlockError::Storage(e.to_string()))?;
        map.insert(lk, (gid, tid));
    }
    Ok(map)
}

fn annotate_blocked_lock_holders(
    tasks: &mut [GoalTask],
    locks: &HashMap<String, (String, String)>,
) {
    for task in tasks.iter_mut() {
        if task.status == GoalTaskStatus::Pending
            && let Some(ref lk) = task.lock_key
            && let Some((holder_gid, holder_tid)) = locks.get(lk)
            && holder_tid != &task.id
        {
            task.blocked_by_lock_holder = Some(format!("{holder_gid}:{holder_tid}"));
        } else {
            task.blocked_by_lock_holder = None;
        }
    }
}

fn load_goal_detail_conn(conn: &Connection, goal_id: &str) -> Result<Option<GoalDetail>> {
    let Some(goal) = load_goal_conn(conn, goal_id)? else {
        return Ok(None);
    };
    let mut tasks = load_goal_tasks_conn(conn, goal_id)?;
    let locks = load_active_locks_map_conn(conn)?;
    annotate_blocked_lock_holders(&mut tasks, &locks);
    let recent_events = load_goal_events_conn(conn, goal_id, 30)?;
    Ok(Some(GoalDetail {
        goal,
        tasks,
        recent_events,
    }))
}

fn insert_goal_event_conn(
    conn: &Connection,
    goal_id: &str,
    task_id: Option<&str>,
    kind: &str,
    detail: &str,
    created_at: i64,
) -> Result<()> {
    let id = format!("gevt-{}", Uuid::new_v4());
    conn.execute(
        "INSERT INTO goal_events (id, goal_id, task_id, kind, detail, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, goal_id, task_id, kind, detail, created_at],
    )
    .map_err(|e| FlockError::Storage(e.to_string()))?;
    Ok(())
}

fn is_blocked_by_failed(
    key: &str,
    by_key: &HashMap<&str, &GoalTask>,
    memo: &mut HashMap<String, bool>,
    visiting: &mut HashSet<String>,
) -> bool {
    if let Some(&cached) = memo.get(key) {
        return cached;
    }
    if !visiting.insert(key.to_string()) {
        return false;
    }
    let blocked = match by_key.get(key) {
        Some(task) => {
            task.status == GoalTaskStatus::Failed
                || task
                    .blocked_by
                    .iter()
                    .any(|dep| is_blocked_by_failed(dep, by_key, memo, visiting))
        }
        None => false,
    };
    visiting.remove(key);
    memo.insert(key.to_string(), blocked);
    blocked
}

fn compute_goal_status(current: GoalStatus, tasks: &[GoalTask]) -> GoalStatus {
    if matches!(
        current,
        GoalStatus::Cancelled | GoalStatus::Paused | GoalStatus::PendingApproval
    ) {
        return current;
    }
    let non_cancelled: Vec<&GoalTask> = tasks
        .iter()
        .filter(|t| t.status != GoalTaskStatus::Cancelled)
        .collect();
    if non_cancelled.is_empty() {
        return GoalStatus::Cancelled;
    }
    if non_cancelled
        .iter()
        .all(|t| t.status == GoalTaskStatus::Done)
    {
        return GoalStatus::Completed;
    }

    let has_failed = non_cancelled
        .iter()
        .any(|t| t.status == GoalTaskStatus::Failed);
    let has_running_or_awaiting = non_cancelled.iter().any(|t| {
        matches!(
            t.status,
            GoalTaskStatus::Running | GoalTaskStatus::NeedsInput | GoalTaskStatus::NeedsReview
        )
    });
    if has_failed && !has_running_or_awaiting {
        let by_key: HashMap<&str, &GoalTask> = non_cancelled
            .iter()
            .map(|t| (t.key.as_str(), *t))
            .collect();
        let mut memo = HashMap::new();
        let mut visiting = HashSet::new();
        let any_runnable_pending = non_cancelled.iter().any(|t| {
            t.status == GoalTaskStatus::Pending
                && !is_blocked_by_failed(t.key.as_str(), &by_key, &mut memo, &mut visiting)
        });
        if !any_runnable_pending {
            return GoalStatus::Failed;
        }
    }

    if non_cancelled.iter().any(|t| {
        matches!(
            t.status,
            GoalTaskStatus::NeedsInput | GoalTaskStatus::NeedsReview | GoalTaskStatus::Failed
        )
    }) {
        return GoalStatus::NeedsAttention;
    }
    GoalStatus::Active
}

fn recompute_and_update_goal_status_conn(
    conn: &Connection,
    goal_id: &str,
    now_ms: i64,
) -> Result<bool> {
    let Some(goal) = load_goal_conn(conn, goal_id)? else {
        return Ok(false);
    };
    let tasks = load_goal_tasks_conn(conn, goal_id)?;
    let next_status = compute_goal_status(goal.status, &tasks);
    let changed = next_status != goal.status;
    conn.execute(
        "UPDATE goals SET status = ?2, updated_at = ?3 WHERE id = ?1",
        params![goal_id, next_status.as_str(), now_ms],
    )
    .map_err(|e| FlockError::Storage(e.to_string()))?;
    if changed && next_status == GoalStatus::Completed {
        requests::publish_completion_on(conn, &goal, &tasks, now_ms)?;
    }
    Ok(changed)
}

fn effective_lock_key(goal: &Goal, task: &GoalTask) -> String {
    task.lock_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("workspace:{}", goal.canonical_workspace))
}

#[derive(Clone, Copy)]
enum TreeAction<'a> {
    Pause,
    Resume,
    Cancel(Option<&'a str>),
}

fn ensure_worker_stopped(conn: &Connection, task_id: &str) -> Result<()> {
    let stopping: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_locks WHERE task_id = ?1)",
            params![task_id],
            |row| row.get(0),
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    if stopping {
        return Err(FlockError::InvalidRequest(format!(
            "task '{task_id}' is still stopping"
        )));
    }
    Ok(())
}

fn ensure_ancestors_enabled(conn: &Connection, goal: &Goal) -> Result<()> {
    let mut next = goal.parent_goal_id.clone();
    let mut seen = HashSet::new();
    while let Some(id) = next {
        if !seen.insert(id.clone()) {
            return Err(FlockError::InvalidRequest("cyclic goal ancestry".into()));
        }
        let Some(parent) = load_goal_conn(conn, &id)? else {
            return Err(FlockError::NotFound(format!("unknown parent goal '{id}'")));
        };
        if matches!(
            parent.status,
            GoalStatus::Paused | GoalStatus::PendingApproval | GoalStatus::Cancelled
        ) {
            return Err(FlockError::InvalidRequest(format!(
                "parent goal '{id}' is {}",
                parent.status
            )));
        }
        next = parent.parent_goal_id;
    }
    Ok(())
}

fn descendant_goal_ids_conn(conn: &Connection, goal_id: &str) -> Result<Vec<String>> {
    let mut stmt = conn
        .prepare(
            "WITH RECURSIVE tree(id) AS (
           SELECT ?1 UNION SELECT g.id FROM goals g JOIN tree ON g.parent_goal_id = tree.id
         ) SELECT id FROM tree WHERE id != ?1",
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
    stmt.query_map(params![goal_id], |row| row.get(0))
        .and_then(|rows| rows.collect())
        .map_err(|e| FlockError::Storage(e.to_string()))
}

/// Called by the request stop transaction, before any waiter can claim more
/// work or report completion. Keep held locks until the Hub confirms exit.
pub(crate) fn cancel_request_goals_on(conn: &Connection, request_id: &str, now: i64) -> Result<()> {
    let linked: Option<String> = conn.query_row(
        "SELECT g.id FROM goals g JOIN goal_events e ON e.goal_id=g.id
         JOIN room_message_requests r ON r.room_id=g.room_id AND r.message_id=e.detail
         WHERE e.kind='request_linked' AND r.request_id=?1 AND r.message_id=?1",
        params![request_id], |row| row.get(0),
    ).optional().map_err(|e| FlockError::Storage(e.to_string()))?;
    if let Some(id) = linked {
        FlockStore::change_goal_tree_on(conn, &id, TreeAction::Cancel(Some("room request stopped")), true, now)?;
    }
    Ok(())
}

fn linked_goal_id(conn: &Connection, room_id: &str, request_id: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT e.goal_id FROM goal_events e JOIN goals g ON g.id = e.goal_id
         WHERE g.room_id = ?1 AND e.kind = 'request_linked' AND e.detail = ?2",
        params![room_id, request_id.trim()], |row| row.get(0),
    ).optional().map_err(|e| FlockError::Storage(e.to_string()))
}

impl FlockStore {
    pub fn get_goal_for_request(&self, room_id: &str, request_id: &str) -> Result<Option<GoalDetail>> {
        let conn = self.lock_conn()?;
        match linked_goal_id(&conn, room_id, request_id)? {
            Some(id) => load_goal_detail_conn(&conn, &id),
            None => Ok(None),
        }
    }

    pub fn get_request_for_goal(&self, room_id: &str, goal_id: &str) -> Result<Option<String>> {
        self.lock_conn()?.query_row(
            "SELECT e.detail FROM goal_events e JOIN goals g ON g.id = e.goal_id
             WHERE g.room_id = ?1 AND e.goal_id = ?2 AND e.kind = 'request_linked'",
            params![room_id, goal_id], |row| row.get(0),
        ).optional().map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Preserve the route chosen at creation even if the peer registry changes.
    pub fn goal_task_was_remote(&self, task_id: &str) -> Result<bool> {
        self.lock_conn()?.query_row(
            // A pre-upgrade task can have a remote cancel receipt but no creation marker.
            "SELECT EXISTS(SELECT 1 FROM goal_events WHERE task_id = ?1
             AND kind IN ('remote_target', 'shutdown_pending'))",
            params![task_id], |row| row.get(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Atomically creates the dedicated room, goal, tasks, and initial event in one transaction.
    pub fn create_goal_with_tasks(
        &self,
        room: &Room,
        goal: &Goal,
        tasks: &[GoalTask],
        initial_event: &GoalEvent,
    ) -> Result<GoalDetail> {
        self.create_goal_with_bindings(Some(room), goal, tasks, initial_event, None, &[])
    }

    pub fn create_goal_in_room(
        &self,
        goal: &Goal,
        tasks: &[GoalTask],
        initial_event: &GoalEvent,
    ) -> Result<GoalDetail> {
        self.create_goal_with_bindings(None, goal, tasks, initial_event, None, &[])
    }

    /// The room claim, DAG, remote targets and request link share one transaction.
    pub fn create_goal_with_bindings(
        &self,
        new_room: Option<&Room>,
        goal: &Goal,
        tasks: &[GoalTask],
        initial_event: &GoalEvent,
        request_id: Option<&str>,
        remote_tasks: &[&str],
    ) -> Result<GoalDetail> {
        self.create_goal_with_request(new_room, goal, tasks, initial_event, request_id, remote_tasks, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_goal_with_request(
        &self,
        new_room: Option<&Room>,
        goal: &Goal,
        tasks: &[GoalTask],
        initial_event: &GoalEvent,
        request_id: Option<&str>,
        remote_tasks: &[&str],
        fingerprint: Option<&str>,
    ) -> Result<GoalDetail> {
        let request_id = request_id.map(str::trim);
        if request_id.is_some_and(|id| id.is_empty() || new_room.is_some()) {
            return Err(FlockError::InvalidRequest("expected a request ID and existing room".into()));
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        // Recheck after acquiring the same write transaction used by tree controls.
        ensure_ancestors_enabled(&tx, goal)?;
        if let Some(id) = &goal.parent_goal_id
            && load_goal_conn(&tx, id)?.is_some_and(|parent| parent.status.is_terminal())
        {
            return Err(FlockError::InvalidRequest(format!(
                "terminal parent goal '{id}'"
            )));
        }
        if let Some(room) = new_room {
            tx.execute(
                "INSERT INTO rooms (id, title, archived, created_at, updated_at, goal_id)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    room.id,
                    room.title,
                    if room.archived { 1 } else { 0 },
                    room.created_at,
                    room.updated_at,
                    Some(&goal.id),
                ],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        } else {
            // Check membership and claim the room in the same transaction as the DAG.
            let room = tx.query_row(
                &format!("SELECT {} FROM rooms WHERE id = ?1", crate::ROOM_COLUMNS),
                params![goal.room_id], crate::row_to_room,
            ).optional().map_err(|e| FlockError::Storage(e.to_string()))?
                .ok_or_else(|| FlockError::NotFound("room not found".into()))?;
            if tasks.iter().any(|t| !room.members.contains(&t.assignee_peer)) {
                return Err(FlockError::InvalidRequest("goal assignees must be room members".into()));
            }
            if !room.archived && let Some(id) = request_id
                && let Some(existing) = linked_goal_id(&tx, &goal.room_id, id)?
                && room.goal_id.as_ref() == Some(&existing)
            {
                if let Some(hash) = fingerprint {
                    requests::check_replay_on(&tx, &existing, hash)?;
                }
                return load_goal_detail_conn(&tx, &existing)?
                    .ok_or_else(|| FlockError::Storage("linked goal missing".into()));
            }
            if room.archived || room.goal_id.is_some() {
                return Err(FlockError::InvalidRequest("room is archived or already has a goal".into()));
            }
            if let Some(id) = request_id {
                requests::check_request_on(&tx, &goal.room_id, id)?;
            }
            tx.execute(
                "UPDATE rooms SET goal_id = ?1, updated_at = ?2 WHERE id = ?3",
                params![goal.id, goal.created_at, goal.room_id],
            ).map_err(|e| FlockError::Storage(e.to_string()))?;
        }

        tx.execute(
            "INSERT INTO goals (
                id, title, description, acceptance, workspace_path, canonical_workspace,
                origin_peer, origin_session, room_id, status, callback_mode,
                lease_timeout_secs, created_at, updated_at,
                parent_goal_id, parent_task_id, root_goal_id, depth, owns_room
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            params![
                goal.id,
                goal.title,
                goal.description,
                goal.acceptance,
                goal.workspace_path,
                goal.canonical_workspace,
                goal.origin_peer,
                goal.origin_session,
                goal.room_id,
                goal.status.as_str(),
                goal.callback_mode.as_str(),
                goal.lease_timeout_secs as i64,
                goal.created_at,
                goal.updated_at,
                goal.parent_goal_id,
                goal.parent_task_id,
                goal.root_goal_id,
                goal.depth as i64,
                new_room.is_some(),
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        for t in tasks {
            let blocked_json = serde_json::to_string(&t.blocked_by)?;
            let projection_json = t
                .projection
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?;
            tx.execute(
                "INSERT INTO goal_tasks (
                    id, goal_id, key, title, instruction, assignee_peer,
                    blocked_by_json, lock_key, verify_cmd, status,
                    summary, question, pending_answer, verify_output,
                    worker_session_id, dispatch_message_id, delivery_id,
                    attempt, retry_count, started_at, lease_expires_at,
                    created_at, updated_at, completion_source, approved_by, workspace_path, projection_json, model, loop_json
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                    ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20,
                    ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29
                 )",
                params![
                    t.id,
                    t.goal_id,
                    t.key,
                    t.title,
                    t.instruction,
                    t.assignee_peer,
                    blocked_json,
                    t.lock_key,
                    t.verify_cmd,
                    t.status.as_str(),
                    t.summary,
                    t.question,
                    t.pending_answer,
                    t.verify_output,
                    t.worker_session_id,
                    t.dispatch_message_id,
                    t.delivery_id,
                    t.attempt as i64,
                    t.retry_count as i64,
                    t.started_at,
                    t.lease_expires_at,
                    t.created_at,
                    t.updated_at,
                    t.completion_source,
                    t.approved_by,
                    t.workspace_path,
                    projection_json,
                    t.model,
                    t.loop_state.as_ref().map(serde_json::to_string).transpose()?,
                ],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }

        for task in tasks.iter().filter(|t| remote_tasks.contains(&t.id.as_str())) {
            insert_goal_event_conn(
                &tx, &goal.id, Some(&task.id), "remote_target", &task.assignee_peer, goal.created_at,
            )?;
        }
        tx.execute(
            "INSERT INTO goal_events (id, goal_id, task_id, kind, detail, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                initial_event.id,
                initial_event.goal_id,
                initial_event.task_id,
                initial_event.kind,
                initial_event.detail,
                initial_event.created_at,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        if let Some(id) = request_id {
            if let Some(hash) = fingerprint {
                insert_goal_event_conn(&tx, &goal.id, None, "request_fingerprint", hash, goal.created_at)?;
            }
            insert_goal_event_conn(&tx, &goal.id, None, "request_linked", id, goal.created_at)?;
        }
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        load_goal_detail_conn(&conn, &goal.id)?
            .ok_or_else(|| FlockError::Storage("newly created goal missing".to_string()))
    }

    pub fn get_goal_detail(&self, goal_id: &str) -> Result<Option<GoalDetail>> {
        let conn = self.lock_conn()?;
        load_goal_detail_conn(&conn, goal_id)
    }

    pub fn get_goal_by_room(&self, room_id: &str) -> Result<Option<GoalDetail>> {
        let conn = self.lock_conn()?;
        let goal_id: Option<String> = conn
            .query_row(
                "SELECT id FROM goals WHERE room_id = ?1 LIMIT 1",
                params![room_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        match goal_id {
            Some(gid) => load_goal_detail_conn(&conn, &gid),
            None => Ok(None),
        }
    }

    pub fn list_goal_details(&self, status_filter: Option<GoalStatus>) -> Result<Vec<GoalDetail>> {
        self.list_goal_details_paged(status_filter, Some(100), Some(0))
    }

    pub fn list_goal_details_paged(
        &self,
        status_filter: Option<GoalStatus>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> Result<Vec<GoalDetail>> {
        let eff_limit = limit.unwrap_or(100).clamp(1, 500) as i64;
        let eff_offset = offset.unwrap_or(0) as i64;
        let conn = self.lock_conn()?;

        let mut goals = Vec::new();
        if let Some(st) = status_filter {
            let sql = format!(
                "SELECT {GOAL_COLUMNS} FROM goals WHERE status = ?1 ORDER BY updated_at DESC, rowid DESC LIMIT ?2 OFFSET ?3"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![st.as_str(), eff_limit, eff_offset], row_to_goal)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                goals.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        } else {
            let sql = format!(
                "SELECT {GOAL_COLUMNS} FROM goals ORDER BY updated_at DESC, rowid DESC LIMIT ?1 OFFSET ?2"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(params![eff_limit, eff_offset], row_to_goal)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                goals.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        }

        if goals.is_empty() {
            return Ok(Vec::new());
        }

        let placeholders: Vec<String> = (1..=goals.len()).map(|i| format!("?{i}")).collect();
        let in_clause = placeholders.join(", ");
        let goal_ids: Vec<String> = goals.iter().map(|g| g.id.clone()).collect();

        // Batch Query 2: all tasks for the selected goals in one round-trip
        let mut tasks_by_goal: HashMap<String, Vec<GoalTask>> = HashMap::with_capacity(goals.len());
        {
            let sql = format!(
                "SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks
                 WHERE goal_id IN ({in_clause})
                 ORDER BY created_at ASC, rowid ASC"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(goal_ids.iter()), row_to_goal_task)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                let task = r.map_err(|e| FlockError::Storage(e.to_string()))?;
                tasks_by_goal
                    .entry(task.goal_id.clone())
                    .or_default()
                    .push(task);
            }
        }

        // Batch Query 3: latest 30 events per goal using SQLite window function
        let mut events_by_goal: HashMap<String, Vec<GoalEvent>> =
            HashMap::with_capacity(goals.len());
        {
            let sql = format!(
                "SELECT {GOAL_EVENT_COLUMNS} FROM (
                    SELECT {GOAL_EVENT_COLUMNS},
                           rowid AS _rid,
                           ROW_NUMBER() OVER (PARTITION BY goal_id ORDER BY created_at DESC, rowid DESC) AS rn
                    FROM goal_events
                    WHERE goal_id IN ({in_clause})
                 )
                 WHERE rn <= 30
                 ORDER BY created_at DESC, _rid DESC"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(goal_ids.iter()), row_to_goal_event)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                let ev = r.map_err(|e| FlockError::Storage(e.to_string()))?;
                events_by_goal
                    .entry(ev.goal_id.clone())
                    .or_default()
                    .push(ev);
            }
        }

        let active_locks = load_active_locks_map_conn(&conn)?;
        let mut out = Vec::with_capacity(goals.len());
        for goal in goals {
            let mut tasks = tasks_by_goal.remove(&goal.id).unwrap_or_default();
            annotate_blocked_lock_holders(&mut tasks, &active_locks);
            let recent_events = events_by_goal.remove(&goal.id).unwrap_or_default();
            out.push(GoalDetail {
                goal,
                tasks,
                recent_events,
            });
        }
        Ok(out)
    }

    pub fn count_goals_under_root(&self, root_goal_id: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM goals WHERE root_goal_id = ?1",
                params![root_goal_id],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(cnt.max(0) as usize)
    }

    pub fn list_descendant_goal_ids(&self, goal_id: &str) -> Result<Vec<String>> {
        let conn = self.lock_conn()?;
        descendant_goal_ids_conn(&conn, goal_id)
    }

    pub fn find_held_lock_by_task(&self, task_id: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT lock_key FROM goal_locks WHERE task_id = ?1 LIMIT 1",
            params![task_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn list_goal_events(
        &self,
        goal_id: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Option<(Vec<GoalEvent>, usize)>> {
        let eff_limit = limit.clamp(1, 200) as i64;
        let eff_offset = offset as i64;
        let conn = self.lock_conn()?;
        if load_goal_conn(&conn, goal_id)?.is_none() {
            return Ok(None);
        }
        let total: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM goal_events WHERE goal_id = ?1",
                params![goal_id],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let sql = format!(
            "SELECT {GOAL_EVENT_COLUMNS} FROM goal_events
             WHERE goal_id = ?1
             ORDER BY created_at DESC, rowid DESC
             LIMIT ?2 OFFSET ?3"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let rows = stmt
            .query_map(params![goal_id, eff_limit, eff_offset], row_to_goal_event)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let mut events = Vec::new();
        for r in rows {
            events.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
        }
        Ok(Some((events, total.max(0) as usize)))
    }

    pub fn extend_task_lease(
        &self,
        task_id: &str,
        new_lease_expires_at: i64,
        now_ms: i64,
    ) -> Result<bool> {
        self.extend_attempt_lease(task_id, None, new_lease_expires_at, now_ms)
    }

    pub fn extend_attempt_lease(
        &self,
        task_id: &str,
        attempt: Option<u32>,
        new_lease_expires_at: i64,
        now_ms: i64,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let updated = conn
            .execute(
                "UPDATE goal_tasks
                 SET lease_expires_at = MAX(COALESCE(lease_expires_at, 0), ?2), updated_at = ?3
                 WHERE id = ?1 AND status = 'running' AND (?4 IS NULL OR attempt = ?4)",
                params![task_id, new_lease_expires_at, now_ms, attempt],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(updated > 0)
    }

    pub fn is_turn_end_review(&self, task_id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT kind = 'turn_end_review' FROM goal_events
             WHERE task_id = ?1 ORDER BY rowid DESC LIMIT 1",
            params![task_id],
            |row| row.get(0),
        )
        .optional()
        .map(|v| v.unwrap_or(false))
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn get_goal_task(&self, task_id: &str) -> Result<Option<GoalTask>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE id = ?1");
        conn.query_row(&sql, params![task_id], row_to_goal_task)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn find_running_task_by_worker_session(
        &self,
        peer_id: &str,
        session_id: &str,
        room_id: Option<&str>,
    ) -> Result<Option<(Goal, GoalTask)>> {
        self.find_session_task(peer_id, session_id, room_id, false)
    }

    /// A late GUI exit may settle a blocked loop only after a real delivery.
    /// A session ID supplied by a still-running CLI's report is insufficient.
    pub fn find_task_for_turn_completion(
        &self,
        peer_id: &str,
        session_id: &str,
        room_id: Option<&str>,
    ) -> Result<Option<(Goal, GoalTask)>> {
        self.find_session_task(peer_id, session_id, room_id, true)
    }

    fn find_session_task(
        &self,
        peer_id: &str,
        session_id: &str,
        room_id: Option<&str>,
        include_stopped: bool,
    ) -> Result<Option<(Goal, GoalTask)>> {
        let conn = self.lock_conn()?;
        // Restrict by room before resolving a reused session ID. An
        // unscoped callback cannot identify one of several active tasks.
        let room = room_id.map(str::trim).filter(|s| !s.is_empty());
        let sql = format!(
            "SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks
             WHERE assignee_peer = ?1 AND worker_session_id = ?2
               AND (status = 'running' OR (?4 AND loop_json IS NOT NULL AND delivery_id IS NOT NULL
                    AND id IN (SELECT task_id FROM goal_locks)))
               AND (?3 IS NULL OR goal_id IN (SELECT id FROM goals WHERE room_id = ?3))
             GROUP BY assignee_peer, worker_session_id HAVING COUNT(*) = 1"
        );
        let Some(task) = conn
            .query_row(&sql, params![peer_id, session_id, room, include_stopped], row_to_goal_task)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };
        let Some(goal) = load_goal_conn(&conn, &task.goal_id)? else {
            return Ok(None);
        };
        Ok(Some((goal, task)))
    }

    /// Atomically scans active goals, verifies `blocked_by`, acquires cross-goal `goal_locks`,
    /// and transitions eligible `pending` tasks to `running`.
    pub fn claim_next_ready_tasks(
        &self,
        now_ms: i64,
        max_claims: usize,
    ) -> Result<Vec<(Goal, GoalTask, Vec<GoalTask>)>> {
        if max_claims == 0 {
            return Ok(Vec::new());
        }
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let goal_sql = format!(
            "SELECT {GOAL_COLUMNS} FROM goals WHERE status IN ('active', 'needs_attention')
             AND NOT EXISTS (SELECT 1 FROM meta WHERE key='global_paused' AND value IN ('1','true'))
             AND NOT EXISTS (SELECT 1 FROM meta WHERE key='room_pause:' || goals.room_id)
             ORDER BY created_at ASC"
        );
        let mut active_goals = Vec::new();
        {
            let mut stmt = tx
                .prepare(&goal_sql)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], row_to_goal)
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            for r in rows {
                active_goals.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
        }

        let mut claimed = Vec::new();
        let mut claimed_locks = HashSet::new();

        'outer: for goal in active_goals {
            let tasks = load_goal_tasks_conn(&tx, &goal.id)?;
            let by_key: HashMap<String, &GoalTask> =
                tasks.iter().map(|t| (t.key.clone(), t)).collect();

            for task in &tasks {
                if claimed.len() >= max_claims {
                    break 'outer;
                }
                if task.status != GoalTaskStatus::Pending {
                    continue;
                }
                let deps_done = task.blocked_by.iter().all(|dep_key| {
                    by_key
                        .get(dep_key)
                        .is_some_and(|dep| dep.status == GoalTaskStatus::Done)
                });
                if !deps_done {
                    continue;
                }

                let lock_key = effective_lock_key(&goal, task);
                if claimed_locks.contains(&lock_key) {
                    continue;
                }

                let inserted = tx
                    .execute(
                        "INSERT OR IGNORE INTO goal_locks (lock_key, goal_id, task_id, acquired_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![lock_key, goal.id, task.id, now_ms],
                    )
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
                if inserted == 0 {
                    continue;
                }
                claimed_locks.insert(lock_key.clone());

                let mut loop_state = task.loop_state.clone();
                if let Some(run) = &mut loop_state {
                    let start = *run.started_at.get_or_insert(now_ms);
                    run.deadline.get_or_insert(start.saturating_add(run.config.max_duration_secs as i64 * 1000));
                    run.phase = flock_core::GoalLoopPhase::Executing;
                    run.report = None;
                    run.reported_at = None;
                }
                let next_attempt = task.attempt.saturating_add(1);
                let lease_ms = (goal.lease_timeout_secs as i64).saturating_mul(1000);
                let lease_expires_at = now_ms.saturating_add(lease_ms);

                tx.execute(
                    "UPDATE goal_tasks
                     SET status = 'running', attempt = ?2, started_at = ?3, lease_expires_at = ?4, updated_at = ?3, loop_json = ?5
                     WHERE id = ?1",
                    params![task.id, next_attempt as i64, now_ms, lease_expires_at, loop_state.as_ref().map(serde_json::to_string).transpose()?],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;

                insert_goal_event_conn(
                    &tx,
                    &goal.id,
                    Some(&task.id),
                    "dispatched",
                    &format!(
                        "Task '{}' claimed lock '{}' (attempt #{})",
                        task.key, lock_key, next_attempt
                    ),
                    now_ms,
                )?;

                let mut updated_task = task.clone();
                updated_task.status = GoalTaskStatus::Running;
                updated_task.attempt = next_attempt;
                updated_task.loop_state = loop_state;
                updated_task.started_at = Some(now_ms);
                updated_task.lease_expires_at = Some(lease_expires_at);
                updated_task.updated_at = now_ms;

                let upstream: Vec<GoalTask> = task
                    .blocked_by
                    .iter()
                    .filter_map(|k| by_key.get(k).map(|t| (*t).clone()))
                    .collect();

                claimed.push((goal.clone(), updated_task, upstream));
            }
        }

        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(claimed)
    }

    pub fn save_inbound_loop_report(&self, id: &str, created_at: i64, report: &flock_core::GoalTaskReportRequest) -> Result<()> {
        let saved = self.lock_conn()?.execute(
            "UPDATE federation_inbound_tasks SET loop_report_json=?3 WHERE task_id=?1 AND created_at=?2
                AND (loop_report_json IS NULL OR loop_report_json=?3)",
            params![id, created_at, serde_json::to_string(report)?],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        if saved != 1 {
            return Err(FlockError::InvalidRequest("inbound loop attempt changed".into()));
        }
        Ok(())
    }

    pub fn inbound_loop_report(&self, id: &str, created_at: i64) -> Result<Option<flock_core::GoalTaskReportRequest>> {
        let json: Option<String> = self.lock_conn()?.query_row(
            "SELECT loop_report_json FROM federation_inbound_tasks WHERE task_id=?1 AND created_at=?2",
            params![id, created_at], |r| r.get(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        json.map(|s| serde_json::from_str(&s).map_err(Into::into)).transpose()
    }

    pub fn running_loop_tasks(&self) -> Result<Vec<GoalTask>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE status='running' AND loop_json IS NOT NULL");
        conn.prepare(&sql)
            .and_then(|mut stmt| stmt.query_map([], row_to_goal_task)?.collect())
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Update only this generation and phase. The report and receipt survive a daemon restart.
    pub fn set_loop_phase(&self, task: &GoalTask, next: &flock_core::GoalLoopState, now: i64) -> Result<GoalDetail> {
        self.write_loop_phase(task, next, now, false)
    }

    /// Resume settlement of the original receipt under its original lock, never a retry.
    pub fn confirm_loop_exit(&self, task: &GoalTask, now: i64) -> Result<GoalDetail> {
        let mut next = task.loop_state.clone().filter(|run| {
            task.status == GoalTaskStatus::NeedsReview && run.phase == flock_core::GoalLoopPhase::Stopped
                && run.stop_reason.as_deref() == Some("shutdown_unconfirmed")
        }).ok_or_else(|| FlockError::InvalidRequest("no blocked loop receipt".into()))?;
        next.phase = flock_core::GoalLoopPhase::Settling;
        next.stop_reason = None;
        self.write_loop_phase(task, &next, now, true)
    }

    fn write_loop_phase(&self, task: &GoalTask, next: &flock_core::GoalLoopState, now: i64, confirmed: bool) -> Result<GoalDetail> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let goal = load_goal_conn(&tx, &task.goal_id)?
            .ok_or_else(|| FlockError::NotFound(task.goal_id.clone()))?;
        let changed = tx.execute(
            "UPDATE goal_tasks SET loop_json=?1, updated_at=?2, status='running',
             lease_expires_at=MAX(COALESCE(lease_expires_at,0),?2+30000)
             WHERE id=?3 AND status=?8 AND attempt=?4 AND loop_json=?5 AND goal_id=?6
             AND EXISTS (SELECT 1 FROM goal_locks WHERE task_id=?3 AND goal_id=?6 AND lock_key=?7)",
            params![serde_json::to_string(next)?, now, task.id, task.attempt, serde_json::to_string(&task.loop_state)?,
                task.goal_id, effective_lock_key(&goal,task), if confirmed { "needs_review" } else { "running" }],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        if changed != 1 {
            return Err(FlockError::InvalidRequest("loop attempt changed".into()));
        }
        if confirmed {
            insert_goal_event_conn(&tx, &task.goal_id, Some(&task.id), "loop_exit_confirmed",
                &format!("Worker exited for attempt #{}", task.attempt), now)?;
            recompute_and_update_goal_status_conn(&tx, &task.goal_id, now)?;
        } else {
            insert_goal_event_conn(&tx, &task.goal_id, Some(&task.id), "loop_phase", &format!("{:?}",next.phase), now)?;
        }
        let detail = load_goal_detail_conn(&tx, &task.goal_id)?.ok_or_else(|| FlockError::NotFound(task.goal_id.clone()))?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(detail)
    }

    /// A completed business round either hands off under the same lock, or
    /// publishes a final outcome and releases it. Stale callbacks do neither.
    pub fn finish_loop_round(
        &self,
        observed: &GoalTask,
        run: &flock_core::GoalLoopState,
        summary: Option<&str>,
        output: Option<&str>,
        now: i64,
    ) -> Result<Option<GoalDetail>> {
        self.commit_loop_state(observed, run, summary, output, now, false)
    }

    /// Mark the task before stopping its worker. Keep the lock through shutdown.
    pub fn interrupt_loop(&self, task: &GoalTask, reason: &str, note: &str, now: i64) -> Result<Option<GoalDetail>> {
        let Some(mut run) = task.loop_state.clone() else { return Ok(None) };
        run.phase = flock_core::GoalLoopPhase::Stopped;
        run.stop_reason = Some(reason.to_owned());
        self.commit_loop_state(task, &run, Some(note), None, now, true)
    }

    fn commit_loop_state(
        &self,
        observed: &GoalTask,
        run: &flock_core::GoalLoopState,
        summary: Option<&str>,
        output: Option<&str>,
        now: i64,
        retain_lock: bool,
    ) -> Result<Option<GoalDetail>> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let Some(goal) = load_goal_conn(&tx, &observed.goal_id)? else {
            return Ok(None);
        };
        if !matches!(goal.status, GoalStatus::Active | GoalStatus::NeedsAttention) {
            return Ok(None);
        }
        let report = observed.loop_state.as_ref().and_then(|state| state.report.as_ref());
        let (status, source) = match run.stop_reason.as_deref() {
            Some("verified_done") => (GoalTaskStatus::Done, Some("verified")),
            Some("reported_done") => (GoalTaskStatus::Done, Some("reported")),
            Some(_) => (GoalTaskStatus::NeedsReview, None),
            None if report.is_some_and(|r| r.status == GoalTaskStatus::NeedsInput) =>
                (GoalTaskStatus::NeedsInput, None),
            None if report.is_some_and(|r| r.status == GoalTaskStatus::Failed) =>
                (GoalTaskStatus::Failed, None),
            None => (GoalTaskStatus::Running, None),
        };
        let question = report.filter(|_| status == GoalTaskStatus::NeedsInput)
            .and_then(|r| r.question.as_deref());
        let advance = status == GoalTaskStatus::Running;
        // A disabled ancestor blocks the next round, never cleanup of this one.
        if advance {
            ensure_ancestors_enabled(&tx, &goal)?;
        }
        let slot = run.slot().filter(|_| advance);
        let peer = slot.map_or(observed.assignee_peer.as_str(), |s| &s.peer);
        let model = slot.map_or(observed.model.as_deref(), |s| s.model.as_deref());
        let reset_session = advance && (run.config.fresh_session || peer != observed.assignee_peer
            || observed.delivery_id.as_deref().is_some_and(|id| id.ends_with("-loop")));
        let changed = tx.execute(
            "UPDATE goal_tasks SET status=?1, loop_json=?2, assignee_peer=?3, model=?4,
               attempt=attempt+?5, started_at=CASE WHEN ?5 THEN ?6 ELSE started_at END,
               lease_expires_at=?7, updated_at=?6, pending_answer=NULL, question=?18,
               worker_session_id=CASE WHEN ?8 THEN NULL ELSE worker_session_id END,
               dispatch_message_id=CASE WHEN ?5 THEN NULL ELSE dispatch_message_id END,
               delivery_id=CASE WHEN ?5 THEN NULL ELSE delivery_id END,
               summary=?9, verify_output=COALESCE(?10,verify_output), completion_source=?11, approved_by=NULL,
               projection_json=?17
             WHERE id=?12 AND goal_id=?13 AND status='running' AND attempt=?14 AND loop_json=?15
               AND EXISTS (SELECT 1 FROM goal_locks WHERE task_id=?12 AND goal_id=?13 AND lock_key=?16)",
            params![
                status.as_str(), serde_json::to_string(run)?, peer, model, advance, now,
                advance.then(|| now.saturating_add(goal.lease_timeout_secs as i64 * 1000)),
                reset_session, summary, output, source, observed.id, goal.id, observed.attempt,
                serde_json::to_string(&observed.loop_state)?, effective_lock_key(&goal, observed),
                observed.projection.as_ref().map(serde_json::to_string).transpose()?,
                question,
            ],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        if changed != 1 {
            return Ok(None);
        }
        if !advance && !retain_lock {
            tx.execute("DELETE FROM goal_locks WHERE task_id=?1", params![observed.id])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
        }
        let kind = match status {
            GoalTaskStatus::NeedsInput | GoalTaskStatus::Failed => status.as_str(),
            _ => run.stop_reason.as_deref().unwrap_or("loop_continue"),
        };
        insert_goal_event_conn(
            &tx, &goal.id, Some(&observed.id), kind,
            &format!("round={} attempt={} peer={} {kind} {}", run.completed_rounds,
                     observed.attempt, observed.assignee_peer, summary.unwrap_or("")),
            now,
        )?;
        recompute_and_update_goal_status_conn(&tx, &goal.id, now)?;
        let detail = load_goal_detail_conn(&tx, &goal.id)?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(detail)
    }

    pub fn record_task_dispatch_binding(
        &self,
        task_id: &str,
        worker_session_id: Option<&str>,
        dispatch_message_id: Option<&str>,
        delivery_id: Option<&str>,
    ) -> Result<Option<GoalTask>> {
        self.record_attempt_binding(
            task_id,
            None,
            worker_session_id,
            dispatch_message_id,
            delivery_id,
        )
    }

    pub fn record_attempt_binding(
        &self,
        task_id: &str,
        attempt: Option<u32>,
        worker_session_id: Option<&str>,
        dispatch_message_id: Option<&str>,
        delivery_id: Option<&str>,
    ) -> Result<Option<GoalTask>> {
        let conn = self.lock_conn()?;
        // A session-only report must still match at write time. Dispatch
        // receipts can supply the actual session selected by the adapter.
        let sql = format!(
            "UPDATE goal_tasks
             SET worker_session_id = COALESCE(NULLIF(TRIM(?2), ''), worker_session_id),
                 dispatch_message_id = COALESCE(NULLIF(TRIM(?3), ''), dispatch_message_id),
                 delivery_id = COALESCE(NULLIF(TRIM(?4), ''), delivery_id), updated_at = ?5
             WHERE id = ?1 AND (?6 IS NULL OR attempt = ?6)
               AND (?6 IS NULL OR ?3 IS NOT NULL OR ?4 IS NOT NULL
                    OR NULLIF(TRIM(?2), '') IS NULL OR NULLIF(TRIM(worker_session_id), '') IS NULL
                    OR TRIM(worker_session_id) = '__new__' OR TRIM(worker_session_id) GLOB '__new__:*'
                    OR TRIM(worker_session_id) = TRIM(?2))
               AND (status IN ('running', 'needs_input') OR
                    (status = 'needs_review' AND
                     (SELECT kind FROM goal_events WHERE task_id = ?1 ORDER BY rowid DESC LIMIT 1)
                        = 'turn_end_review'))
             RETURNING {GOAL_TASK_COLUMNS}"
        );
        conn.query_row(
            &sql,
            params![
                task_id,
                worker_session_id,
                dispatch_message_id,
                delivery_id,
                flock_core::now_unix_ms(),
                attempt
            ],
            row_to_goal_task,
        )
        .optional()
        .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// A runtime may confirm submission after pause/cancel/expiry marked
    /// this attempt. Keep the cancellation target until its lock is released.
    pub fn record_stopped_attempt_delivery(
        &self,
        task_id: &str,
        attempt: u32,
        session: Option<&str>,
        delivery_id: &str,
    ) -> Result<()> {
        self.lock_conn()?
            .execute(
                "UPDATE goal_tasks SET delivery_id = ?3,
                     worker_session_id = COALESCE(?4, worker_session_id)
                 WHERE id = ?1 AND attempt = ?2 AND status != 'running'
                   AND EXISTS (SELECT 1 FROM goal_locks WHERE task_id = ?1)",
                params![task_id, attempt, delivery_id, session],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn transition_task_and_release_lock(
        &self,
        task_id: &str,
        expected_statuses: &[GoalTaskStatus],
        new_status: GoalTaskStatus,
        summary: Option<String>,
        question: Option<String>,
        verify_output: Option<String>,
        clear_pending_answer: bool,
        event_kind: &str,
        event_detail: &str,
        now_ms: i64,
    ) -> Result<Option<(GoalDetail, GoalTask, bool)>> {
        self.transition_attempt_and_release_lock(
            task_id,
            None,
            expected_statuses,
            new_status,
            summary,
            question,
            verify_output,
            clear_pending_answer,
            event_kind,
            event_detail,
            now_ms,
        )
    }

    /// A report or verification result may arrive after pause/resume or retry.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_attempt_and_release_lock(
        &self,
        task_id: &str,
        attempt: Option<u32>,
        expected_statuses: &[GoalTaskStatus],
        new_status: GoalTaskStatus,
        summary: Option<String>,
        question: Option<String>,
        verify_output: Option<String>,
        clear_pending_answer: bool,
        event_kind: &str,
        event_detail: &str,
        now_ms: i64,
    ) -> Result<Option<(GoalDetail, GoalTask, bool)>> {
        self.transition_attempt_with_findings(
            task_id, attempt, expected_statuses, new_status, summary, question, verify_output,
            clear_pending_answer, event_kind, event_detail, now_ms, None,
        )
    }

    /// Keep findings and the accepted transition in the same attempt transaction.
    #[allow(clippy::too_many_arguments)]
    pub fn transition_attempt_with_findings(
        &self,
        task_id: &str,
        attempt: Option<u32>,
        expected_statuses: &[GoalTaskStatus],
        new_status: GoalTaskStatus,
        summary: Option<String>,
        question: Option<String>,
        verify_output: Option<String>,
        clear_pending_answer: bool,
        event_kind: &str,
        event_detail: &str,
        now_ms: i64,
        findings: Option<&[serde_json::Value]>,
    ) -> Result<Option<(GoalDetail, GoalTask, bool)>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let sql = format!("SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE id = ?1");
        let Some(mut task) = tx
            .query_row(&sql, params![task_id], row_to_goal_task)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Ok(None);
        };

        if !expected_statuses.contains(&task.status) || attempt.is_some_and(|a| a != task.attempt) {
            return Ok(None);
        }

        if let Some(s) = summary {
            task.summary = Some(s);
        }
        if let Some(q) = question {
            task.question = Some(q);
        } else if new_status != GoalTaskStatus::NeedsInput {
            task.question = None;
        }
        if let Some(vo) = verify_output {
            task.verify_output = Some(vo);
        }
        if clear_pending_answer {
            task.pending_answer = None;
        }
        task.status = new_status;
        if new_status == GoalTaskStatus::Done {
            task.completion_source = Some(if event_detail.contains("turn end fallback") {
                "auto_fallback".to_string()
            } else if event_kind == "verified" || event_kind == "verified_local_projection" {
                event_kind.to_string()
            } else {
                "reported".to_string()
            });
            task.approved_by = None;
        }
        task.lease_expires_at = None;
        task.updated_at = now_ms;

        tx.execute(
            "UPDATE goal_tasks
             SET status = ?2, summary = ?3, question = ?4, pending_answer = ?5,
                 verify_output = ?6, lease_expires_at = NULL, updated_at = ?7,
                 completion_source = ?8, approved_by = ?9
             WHERE id = ?1",
            params![
                task.id,
                task.status.as_str(),
                task.summary,
                task.question,
                task.pending_answer,
                task.verify_output,
                now_ms,
                task.completion_source,
                task.approved_by,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        tx.execute("DELETE FROM goal_locks WHERE task_id = ?1", params![task.id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        // The status event must stay last for is_turn_end_review and binding checks.
        if let Some(items) = findings {
            let detail = serde_json::json!({
                "version": 1, "attempt": task.attempt, "findings": items,
            });
            insert_goal_event_conn(
                &tx, &task.goal_id, Some(&task.id), "findings", &detail.to_string(), now_ms,
            )?;
        }
        insert_goal_event_conn(
            &tx,
            &task.goal_id,
            Some(&task.id),
            event_kind,
            event_detail,
            now_ms,
        )?;

        let goal_changed = recompute_and_update_goal_status_conn(&tx, &task.goal_id, now_ms)?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;

        let detail = load_goal_detail_conn(&conn, &task.goal_id)?
            .ok_or_else(|| FlockError::Storage("goal missing after task transition".to_string()))?;
        Ok(Some((detail, task, goal_changed)))
    }

    pub fn answer_needs_input_task(
        &self,
        goal_id: &str,
        task_id: &str,
        answer: &str,
        now_ms: i64,
    ) -> Result<(GoalDetail, GoalTask, bool)> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let Some(goal) = load_goal_conn(&tx, goal_id)? else {
            return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
        };
        if matches!(goal.status, GoalStatus::Completed | GoalStatus::Cancelled | GoalStatus::PendingApproval) {
            return Err(FlockError::InvalidRequest(format!(
                "goal '{goal_id}' is already {}",
                goal.status
            )));
        }

        let sql = format!("SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE id = ?1 AND goal_id = ?2");
        let Some(mut task) = tx
            .query_row(&sql, params![task_id, goal_id], row_to_goal_task)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Err(FlockError::NotFound(format!(
                "unknown task '{task_id}' in goal '{goal_id}'"
            )));
        };

        if task.status != GoalTaskStatus::NeedsInput {
            return Err(FlockError::InvalidRequest(format!(
                "task '{}' is '{}' (expected 'needs_input')",
                task.key, task.status
            )));
        }

        let lock_key = effective_lock_key(&goal, &task);
        // The immediate answer path claims the same workspace as the normal
        // scheduler. A pause queues the answer for the original worker.
        let can_claim_now = goal.status != GoalStatus::Paused
            && tx
                .execute(
                    "INSERT OR IGNORE INTO goal_locks (lock_key, goal_id, task_id, acquired_at)
                     SELECT ?1, ?2, ?3, ?4
                     WHERE NOT EXISTS (SELECT 1 FROM meta WHERE key='global_paused' AND value IN ('1','true'))
                       AND NOT EXISTS (SELECT 1 FROM meta WHERE key='room_pause:' || ?5)",
                    params![lock_key, goal.id, task.id, now_ms, goal.room_id],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?
                > 0;

        task.pending_answer = Some(answer.to_string());
        task.question = None;
        task.updated_at = now_ms;
        // An answer reuses the session, but a prior local delivery is not
        // evidence that this turn was submitted. Keep scoped remote handles.
        task.dispatch_message_id = None;
        task.delivery_id = task.delivery_id.filter(|id| {
            id.strip_prefix(task.id.as_str())
                .is_some_and(|suffix| suffix.starts_with("-attempt-"))
        });

        if can_claim_now {
            task.status = GoalTaskStatus::Running;
            task.attempt = task.attempt.saturating_add(1);
            task.started_at = Some(now_ms);
            let lease_ms = (goal.lease_timeout_secs as i64).saturating_mul(1000);
            task.lease_expires_at = Some(now_ms.saturating_add(lease_ms));
        } else {
            task.status = GoalTaskStatus::Pending;
            task.lease_expires_at = None;
        }

        tx.execute(
            "UPDATE goal_tasks
             SET status = ?2, question = NULL, pending_answer = ?3, attempt = ?4,
                 started_at = ?5, lease_expires_at = ?6, updated_at = ?7,
                 dispatch_message_id = NULL, delivery_id = ?8
             WHERE id = ?1",
            params![
                task.id,
                task.status.as_str(),
                task.pending_answer,
                task.attempt as i64,
                task.started_at,
                task.lease_expires_at,
                now_ms,
                task.delivery_id,
            ],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        insert_goal_event_conn(
            &tx,
            &goal.id,
            Some(&task.id),
            "answered",
            &format!(
                "Answer submitted for task '{}' ({})",
                task.key,
                if can_claim_now {
                    "resuming immediately"
                } else {
                    "queued waiting for lock/resume"
                }
            ),
            now_ms,
        )?;

        recompute_and_update_goal_status_conn(&tx, &goal.id, now_ms)?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;

        let detail = load_goal_detail_conn(&conn, goal_id)?
            .ok_or_else(|| FlockError::Storage("goal missing after answer".to_string()))?;
        Ok((detail, task, can_claim_now))
    }

    pub fn retry_task(&self, goal_id: &str, task_id: &str, now_ms: i64) -> Result<GoalDetail> {
        self.retry_task_with_guidance(goal_id, task_id, now_ms, false, None)
    }

    pub fn retry_task_with_guidance(
        &self, goal_id: &str, task_id: &str, now_ms: i64, human: bool, guidance: Option<&str>,
    ) -> Result<GoalDetail> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let Some(goal) = load_goal_conn(&tx, goal_id)? else {
            return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
        };
        if matches!(goal.status, GoalStatus::Completed | GoalStatus::Cancelled) {
            return Err(FlockError::InvalidRequest(format!(
                "goal '{goal_id}' is already {}",
                goal.status
            )));
        }

        requests::ensure_request_active_on(&tx, goal_id)?;
        let sql = format!("SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE id = ?1 AND goal_id = ?2");
        let Some(task) = tx
            .query_row(&sql, params![task_id, goal_id], row_to_goal_task)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Err(FlockError::NotFound(format!(
                "unknown task '{task_id}' in goal '{goal_id}'"
            )));
        };

        if !matches!(
            task.status,
            GoalTaskStatus::Failed | GoalTaskStatus::NeedsReview
        ) {
            return Err(FlockError::InvalidRequest(format!(
                "task '{}' is '{}' and cannot be retried",
                task.key, task.status
            )));
        }

        if goal.status != GoalStatus::Paused {
            ensure_ancestors_enabled(&tx, &goal)?;
        }
        ensure_worker_stopped(&tx, task_id)?;
        let next_retry = task.retry_count.saturating_add(1);
        let mut run = task.loop_state.clone();
        if let Some(r) = &mut run {
            if human {
                r.stagnant_cycles = 0;
                r.fingerprints.clear();
                r.cycle_samples.clear();
                r.extra_rounds = r.extra_rounds.saturating_add(r.config.max_rounds);
                r.extra_seconds = r.extra_seconds.saturating_add(r.config.max_duration_secs);
                r.deadline = Some(r.deadline.unwrap_or(now_ms).max(now_ms)
                    .saturating_add(r.config.max_duration_secs as i64 * 1000));
                if let Some(text) = guidance.map(str::trim).filter(|s| !s.is_empty()) {
                    r.guidance = Some(text.to_string());
                }
                insert_goal_event_conn(&tx, goal_id, Some(task_id), "loop_extended",
                    &format!("human +{} rounds +{}s, completed={} limit={} deadline={:?} {}",
                        r.config.max_rounds, r.config.max_duration_secs, r.completed_rounds,
                        r.round_limit(), r.deadline, guidance.unwrap_or_default()), now_ms)?;
            } else if r.stop_reason.is_some() || r.completed_rounds >= r.round_limit()
                || r.deadline.is_some_and(|end| end <= now_ms) {
                return Err(FlockError::PermissionDenied("only human Retry may restart a stopped loop".into()));
            }
            r.stop_reason = None;
            r.phase = flock_core::GoalLoopPhase::Executing;
            r.report = None;
            r.reported_at = None;
        }
        let slot = run.as_ref().and_then(|r| r.slot());
        tx.execute(
            "UPDATE goal_tasks
             SET status = 'pending', retry_count = ?2, summary = NULL, question = NULL,
                 pending_answer = NULL, verify_output = CASE WHEN ?4 IS NOT NULL THEN verify_output END,
                 worker_session_id = NULL, dispatch_message_id = NULL, delivery_id = NULL, started_at = NULL,
                 lease_expires_at = NULL, completion_source = NULL, approved_by = NULL,
                 updated_at = ?3, loop_json = ?4, assignee_peer = ?5, model = ?6
             WHERE id = ?1",
            params![task.id, next_retry as i64, now_ms, run.as_ref().map(serde_json::to_string).transpose()?,
                slot.map_or(task.assignee_peer.as_str(), |s| &s.peer),
                slot.map_or(task.model.as_deref(), |s| s.model.as_deref())],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        insert_goal_event_conn(
            &tx,
            goal_id,
            Some(&task.id),
            "retried",
            &format!("Task '{}' queued for retry (#{next_retry})", task.key),
            now_ms,
        )?;
        recompute_and_update_goal_status_conn(&tx, goal_id, now_ms)?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;

        load_goal_detail_conn(&conn, goal_id)?
            .ok_or_else(|| FlockError::Storage("goal missing after retry".to_string()))
    }

    pub fn approve_goal_or_task(
        &self,
        goal_id: &str,
        task_id: Option<&str>,
        now_ms: i64,
    ) -> Result<GoalDetail> {
        self.approve_goal_or_task_with_note(goal_id, task_id, None, now_ms)
    }

    pub fn approve_goal_or_task_with_note(
        &self,
        goal_id: &str,
        task_id: Option<&str>,
        approval_note: Option<&str>,
        now_ms: i64,
    ) -> Result<GoalDetail> {
        const GENERIC_FALLBACK_SUMMARY: &str =
            "Worker turn completed without calling flock_goal(report); review output before approving.";

        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let Some(goal) = load_goal_conn(&tx, goal_id)? else {
            return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
        };
        if matches!(goal.status, GoalStatus::Completed | GoalStatus::Cancelled) {
            return Err(FlockError::InvalidRequest(format!(
                "goal '{goal_id}' is already {}",
                goal.status
            )));
        }

        if let Some(tid) = task_id.map(str::trim).filter(|s| !s.is_empty()) {
            let sql = format!(
                "SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE id = ?1 AND goal_id = ?2"
            );
            let Some(task) = tx
                .query_row(&sql, params![tid, goal_id], row_to_goal_task)
                .optional()
                .map_err(|e| FlockError::Storage(e.to_string()))?
            else {
                return Err(FlockError::NotFound(format!(
                    "unknown task '{tid}' in goal '{goal_id}'"
                )));
            };
            if task.status != GoalTaskStatus::NeedsReview {
                return Err(FlockError::InvalidRequest(format!(
                    "task '{}' is '{}' (expected 'needs_review')",
                    task.key, task.status
                )));
            }
            ensure_worker_stopped(&tx, tid)?;
            let note_trimmed = approval_note.map(str::trim).filter(|s| !s.is_empty());
            let next_summary = match note_trimmed {
                Some(note) => Some(note.to_string()),
                None => match task.summary.as_deref().map(str::trim) {
                    None | Some("") | Some(GENERIC_FALLBACK_SUMMARY) => {
                        Some("Manually approved as done by human.".to_string())
                    }
                    Some(existing) => Some(existing.to_string()),
                },
            };
            tx.execute(
                "UPDATE goal_tasks
                 SET status = 'done', summary = ?2, completion_source = 'human_override',
                     approved_by = 'human', lease_expires_at = NULL, updated_at = ?3
                 WHERE id = ?1",
                params![task.id, next_summary, now_ms],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
            insert_goal_event_conn(
                &tx,
                goal_id,
                Some(&task.id),
                "approved",
                &format!("Task '{}' manually approved as done (human_override)", task.key),
                now_ms,
            )?;
            recompute_and_update_goal_status_conn(&tx, goal_id, now_ms)?;
        } else if goal.status == GoalStatus::PendingApproval {
            ensure_ancestors_enabled(&tx, &goal)?;
            tx.execute(
                "UPDATE goals SET status = 'active', updated_at = ?2 WHERE id = ?1",
                params![goal_id, now_ms],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
            insert_goal_event_conn(
                &tx,
                goal_id,
                None,
                "approved",
                "Goal verification commands approved; execution started",
                now_ms,
            )?;
        } else {
            return Err(FlockError::InvalidRequest(
                "approve requires goal in 'pending_approval' or a 'task_id' in 'needs_review'"
                    .to_string(),
            ));
        }

        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        load_goal_detail_conn(&conn, goal_id)?
            .ok_or_else(|| FlockError::Storage("goal missing after approve".to_string()))
    }

    pub fn renew_task_lease(
        &self,
        goal_id: &str,
        task_id: &str,
        extend_secs: u64,
        caller_label: &str,
        now_ms: i64,
    ) -> Result<GoalDetail> {
        self.renew_attempt_lease(goal_id, task_id, None, extend_secs, caller_label, now_ms)
    }

    pub fn renew_attempt_lease(
        &self,
        goal_id: &str,
        task_id: &str,
        attempt: Option<u32>,
        extend_secs: u64,
        caller_label: &str,
        now_ms: i64,
    ) -> Result<GoalDetail> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let sql =
            format!("SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks WHERE id = ?1 AND goal_id = ?2");
        let Some(task) = tx
            .query_row(&sql, params![task_id, goal_id], row_to_goal_task)
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?
        else {
            return Err(FlockError::NotFound(format!(
                "unknown task '{task_id}' in goal '{goal_id}'"
            )));
        };
        if attempt.is_some_and(|expected| expected != task.attempt) {
            return Err(FlockError::InvalidRequest(
                "task attempt changed before lease renewal".into(),
            ));
        }
        if task.status != GoalTaskStatus::Running {
            return Err(FlockError::InvalidRequest(format!(
                "task '{}' is '{}' (expected 'running' to renew lease)",
                task.key, task.status
            )));
        }
        let extend_ms = (extend_secs.clamp(60, 7200) as i64).saturating_mul(1000);
        let new_expires = now_ms.saturating_add(extend_ms);
        tx.execute(
            "UPDATE goal_tasks
             SET lease_expires_at = MAX(COALESCE(lease_expires_at, 0), ?2), updated_at = ?3
             WHERE id = ?1 AND status = 'running'",
            params![task.id, new_expires, now_ms],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        insert_goal_event_conn(
            &tx,
            goal_id,
            Some(&task.id),
            "lease_renewed",
            &format!(
                "Task '{}' lease renewed by '{}' (+{}s)",
                task.key,
                caller_label,
                extend_secs.clamp(60, 7200)
            ),
            now_ms,
        )?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        load_goal_detail_conn(&conn, goal_id)?
            .ok_or_else(|| FlockError::Storage("goal missing after lease renewal".to_string()))
    }

    pub fn approve_goal_without_verify(&self, goal_id: &str, now_ms: i64) -> Result<GoalDetail> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let Some(goal) = load_goal_conn(&tx, goal_id)? else {
            return Err(FlockError::NotFound(format!("unknown goal '{goal_id}'")));
        };
        if goal.status != GoalStatus::PendingApproval {
            return Err(FlockError::InvalidRequest(format!(
                "goal '{goal_id}' is '{}' (expected 'pending_approval')",
                goal.status
            )));
        }

        ensure_ancestors_enabled(&tx, &goal)?;
        tx.execute(
            "UPDATE goal_tasks SET verify_cmd = NULL, updated_at = ?2 WHERE goal_id = ?1 AND verify_cmd IS NOT NULL",
            params![goal_id, now_ms],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute(
            "UPDATE goals SET status = 'active', updated_at = ?2 WHERE id = ?1",
            params![goal_id, now_ms],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;
        insert_goal_event_conn(
            &tx,
            goal_id,
            None,
            "approved_without_verify",
            "Verification commands rejected/skipped; starting tasks without verify_cmd",
            now_ms,
        )?;

        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        load_goal_detail_conn(&conn, goal_id)?
            .ok_or_else(|| FlockError::Storage("goal missing after skip_verify".to_string()))
    }

    pub fn set_goal_pause_state(
        &self,
        goal_id: &str,
        paused: bool,
        now_ms: i64,
    ) -> Result<GoalDetail> {
        let action = if paused {
            TreeAction::Pause
        } else {
            TreeAction::Resume
        };
        self.change_goal_tree(goal_id, action, false, now_ms)?;
        self.get_goal_detail(goal_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{goal_id}'")))
    }

    pub fn cancel_goal(
        &self,
        goal_id: &str,
        reason: Option<&str>,
        now_ms: i64,
    ) -> Result<(GoalDetail, Vec<GoalTask>)> {
        let (detail, running) = self.cancel_goal_mark_only(goal_id, reason, now_ms)?;
        self.release_stopped_task_locks(&running)?;
        Ok((detail, running))
    }

    pub fn cancel_goal_mark_only(
        &self,
        goal_id: &str,
        reason: Option<&str>,
        now_ms: i64,
    ) -> Result<(GoalDetail, Vec<GoalTask>)> {
        let (mut changed, running) =
            self.change_goal_tree(goal_id, TreeAction::Cancel(reason), false, now_ms)?;
        let detail = match changed.pop() {
            Some(detail) => detail,
            None => self
                .get_goal_detail(goal_id)?
                .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{goal_id}'")))?,
        };
        Ok((detail, running))
    }

    /// Mark the entire subtree before waiting for any worker. The hub stops the
    /// returned attempts before releasing their locks, including on pause.
    pub fn control_goal_tree_mark_only(
        &self,
        goal_id: &str,
        action: &str,
        reason: Option<&str>,
        now_ms: i64,
    ) -> Result<(Vec<GoalDetail>, Vec<GoalTask>)> {
        let action = match action {
            "pause" => TreeAction::Pause,
            "resume" => TreeAction::Resume,
            "cancel" => TreeAction::Cancel(reason),
            _ => {
                return Err(FlockError::InvalidRequest(format!(
                    "invalid tree action '{action}'"
                )));
            }
        };
        self.change_goal_tree(goal_id, action, true, now_ms)
    }

    fn change_goal_tree(
        &self,
        goal_id: &str,
        action: TreeAction<'_>,
        cascade: bool,
        now_ms: i64,
    ) -> Result<(Vec<GoalDetail>, Vec<GoalTask>)> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let result = Self::change_goal_tree_on(&tx, goal_id, action, cascade, now_ms)?;
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(result)
    }

    fn change_goal_tree_on(
        tx: &Connection,
        goal_id: &str,
        action: TreeAction<'_>,
        cascade: bool,
        now_ms: i64,
    ) -> Result<(Vec<GoalDetail>, Vec<GoalTask>)> {
        let root = load_goal_conn(&tx, goal_id)?
            .ok_or_else(|| FlockError::NotFound(format!("unknown goal '{goal_id}'")))?;
        if !matches!(action, TreeAction::Cancel(_)) {
            if root.status == GoalStatus::PendingApproval || root.status.is_terminal() {
                return Err(FlockError::InvalidRequest(format!(
                    "cannot pause/resume goal '{goal_id}' in state '{}'",
                    root.status
                )));
            }
            if matches!(action, TreeAction::Resume) {
                ensure_ancestors_enabled(&tx, &root)?;
            }
        }
        let mut ids = vec![goal_id.to_string()];
        if cascade {
            ids.extend(descendant_goal_ids_conn(&tx, goal_id)?);
        }
        let mut changed = Vec::new();
        let mut running = Vec::new();
        for id in ids {
            let Some(goal) = load_goal_conn(&tx, &id)? else {
                continue;
            };
            let direct = id == goal_id;
            if goal.status.is_terminal() {
                if direct {
                    break;
                }
                continue;
            }
            let (status, kind, detail) = match action {
                TreeAction::Pause
                    if matches!(goal.status, GoalStatus::Active | GoalStatus::NeedsAttention) =>
                {
                    let tasks = load_goal_tasks_conn(&tx, &id)?;
                    running.extend(
                        tasks
                            .into_iter()
                            .filter(|t| t.status == GoalTaskStatus::Running),
                    );
                    // Mark-only pause needs the old binding for a shutdown
                    // retry. Clear it atomically with the lock instead.
                    tx.execute(
                        "UPDATE goal_tasks SET status = 'pending', started_at = NULL,
                         lease_expires_at = NULL, dispatch_message_id = NULL,
                         worker_session_id = CASE WHEN ?3 THEN worker_session_id END,
                         delivery_id = CASE WHEN ?3 THEN delivery_id END,
                         updated_at = ?2 WHERE goal_id = ?1 AND status = 'running'",
                        params![id, now_ms, cascade],
                    ).map_err(|e| FlockError::Storage(e.to_string()))?;
                    if direct {
                        (GoalStatus::Paused, "paused", "Goal paused".to_string())
                    } else {
                        (GoalStatus::Paused, "paused_by_parent", goal_id.to_string())
                    }
                }
                TreeAction::Resume if goal.status == GoalStatus::Paused => {
                    // A child already paused independently must stay paused.
                    if !direct {
                        let owner: Option<String> = tx.query_row(
                            "SELECT CASE WHEN kind = 'paused_by_parent' THEN detail ELSE '' END
                             FROM goal_events WHERE goal_id = ?1 AND kind IN ('paused','paused_by_parent')
                             ORDER BY rowid DESC LIMIT 1",
                            params![id], |row| row.get(0),
                        ).optional().map_err(|e| FlockError::Storage(e.to_string()))?;
                        if owner.as_deref() != Some(goal_id) {
                            continue;
                        }
                    }
                    let tasks = load_goal_tasks_conn(&tx, &id)?;
                    (
                        compute_goal_status(GoalStatus::Active, &tasks),
                        "resumed",
                        "Goal resumed".to_string(),
                    )
                }
                TreeAction::Cancel(reason) => {
                    let tasks = load_goal_tasks_conn(&tx, &id)?;
                    running.extend(
                        tasks
                            .into_iter()
                            .filter(|t| t.status == GoalTaskStatus::Running),
                    );
                    tx.execute(
                        "UPDATE goal_tasks SET status = 'cancelled', lease_expires_at = NULL,
                         question = NULL, pending_answer = NULL, updated_at = ?2
                         WHERE goal_id = ?1 AND status IN ('pending', 'running', 'needs_input', 'needs_review')",
                        params![id, now_ms],
                    ).map_err(|e| FlockError::Storage(e.to_string()))?;
                    let detail = if direct {
                        reason
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|r| format!("Goal cancelled: {r}"))
                            .unwrap_or_else(|| "Goal cancelled".to_string())
                    } else {
                        format!("Cascaded from cancelled parent goal '{goal_id}'")
                    };
                    (GoalStatus::Cancelled, "cancelled", detail)
                }
                _ if direct => break,
                _ => continue,
            };
            tx.execute(
                "UPDATE goals SET status = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, status.as_str(), now_ms],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
            insert_goal_event_conn(&tx, &id, None, kind, &detail, now_ms)?;
            if !cascade && matches!(action, TreeAction::Pause) {
                tx.execute("DELETE FROM goal_locks WHERE goal_id = ?1", params![id])
                    .map_err(|e| FlockError::Storage(e.to_string()))?;
            }
            if let Some(detail) = load_goal_detail_conn(&tx, &id)? {
                changed.push(detail);
            }
        }
        Ok((changed, running))
    }

    /// Only marked attempts still holding a lock need shutdown recovery.
    pub fn stopped_tasks_with_locks(&self, stopped_by: i64) -> Result<Vec<GoalTask>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {GOAL_TASK_COLUMNS} FROM goal_tasks
             WHERE id IN (SELECT task_id FROM goal_locks)
               AND status != 'running' AND updated_at <= ?1
             ORDER BY updated_at"
        );
        conn.prepare(&sql)
            .and_then(|mut stmt| {
                stmt.query_map(params![stopped_by], row_to_goal_task)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// A cancellation receipt covers the request only. Keep the lock until recovery.
    pub fn record_shutdown_pending(&self, task: &GoalTask, accepted: bool, now: i64) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        let held: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM goal_tasks t JOIN goal_locks l ON l.task_id = t.id
             WHERE t.id = ?1 AND t.attempt = ?2 AND t.status != 'running')",
            params![task.id, task.attempt], |row| row.get(0),
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        if held {
            let receipt = if accepted { "accepted" } else { "unacknowledged" };
            insert_goal_event_conn(&tx, &task.goal_id, Some(&task.id), "shutdown_pending",
                &format!("Remote cancel {receipt} for attempt #{}. Worker exit unconfirmed, lock retained.", task.attempt), now)?;
        }
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))
    }

    /// Cleanup belongs to the interrupted attempts, never to a newer dispatch.
    pub fn release_stopped_task_locks(&self, tasks: &[GoalTask]) -> Result<()> {
        self.release_stopped_locks(tasks, None)
    }

    pub fn release_unconfirmed_task_lock(&self, task: &GoalTask, now_ms: i64) -> Result<()> {
        self.release_stopped_locks(std::slice::from_ref(task), Some(now_ms))
    }

    fn release_stopped_locks(&self, tasks: &[GoalTask], cutoff: Option<i64>) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        for task in tasks {
            let released = tx
                .execute(
                    "DELETE FROM goal_locks WHERE task_id = ?1 AND EXISTS (
                 SELECT 1 FROM goal_tasks WHERE id = ?1 AND attempt = ?2 AND status != 'running'
                    AND (?3 OR loop_json IS NULL))",
                    params![task.id, task.attempt, cutoff.is_none()],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            if released == 0 {
                continue;
            }
            tx.execute(
                "UPDATE goal_tasks SET worker_session_id = NULL, delivery_id = NULL
                 WHERE id = ?1 AND status = 'pending'",
                params![task.id],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
            if let Some(now) = cutoff {
                insert_goal_event_conn(
                    &tx,
                    &task.goal_id,
                    Some(&task.id),
                    "shutdown_unconfirmed",
                    &format!(
                        "Released lock after shutdown grace period for attempt #{} without confirmation",
                        task.attempt
                    ),
                    now,
                )?;
            }
        }
        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))
    }

    pub fn release_goal_locks(&self, goal_id: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let deleted = conn
            .execute("DELETE FROM goal_locks WHERE goal_id = ?1", params![goal_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(deleted)
    }

    pub fn delete_goal(&self, goal_id: &str) -> Result<Option<String>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        let Some(goal) = load_goal_conn(&tx, goal_id)? else {
            return Ok(None);
        };
        let stopping: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM goal_locks WHERE goal_id = ?1)",
                params![goal_id],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if stopping || !goal.status.is_terminal() {
            return Err(FlockError::InvalidRequest(format!(
                "goal '{}' is '{}' and cannot be deleted; cancel it first",
                goal_id, goal.status
            )));
        }
        let active_child_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM goals
                 WHERE parent_goal_id = ?1
                   AND status NOT IN ('completed', 'failed', 'cancelled')",
                params![goal_id],
                |row| row.get(0),
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if active_child_count > 0 {
            return Err(FlockError::InvalidRequest(format!(
                "goal '{}' has {active_child_count} active child goal(s); cancel them first",
                goal_id
            )));
        }

        // Detach a pre-existing conversation before dedicated-room cleanup.
        tx.execute(
            "UPDATE rooms SET goal_id = NULL WHERE id = ?1 AND goal_id = ?2
             AND EXISTS (SELECT 1 FROM goals WHERE id = ?2 AND owns_room = 0)",
            params![goal.room_id, goal_id],
        ).map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM federation_goal_links WHERE local_goal_id = ?1", params![goal_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM goal_locks WHERE goal_id = ?1", params![goal_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM goal_events WHERE goal_id = ?1", params![goal_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM goal_tasks WHERE goal_id = ?1", params![goal_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        tx.execute("DELETE FROM goals WHERE id = ?1", params![goal_id])
            .map_err(|e| FlockError::Storage(e.to_string()))?;

        // Clean up the dedicated `[Goal]` room bound to this goal so deleted goals
        // never leave orphan `goal_id = NULL` rooms behind in `flock rooms` or the UI.
        let owned_room: Option<String> = tx
            .query_row(
                "SELECT id FROM rooms WHERE id = ?1 AND goal_id = ?2 LIMIT 1",
                params![goal.room_id, goal_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        if let Some(ref rid) = owned_room {
            tx.execute("DELETE FROM deliveries WHERE room_id = ?1", params![rid])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            tx.execute("DELETE FROM messages WHERE room_id = ?1", params![rid])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            tx.execute("DELETE FROM rooms WHERE id = ?1", params![rid])
                .map_err(|e| FlockError::Storage(e.to_string()))?;
        } else {
            tx.execute(
                "UPDATE rooms SET goal_id = NULL WHERE goal_id = ?1",
                params![goal_id],
            )
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        }

        tx.commit().map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(Some(goal.room_id))
    }

    pub fn expire_stale_leases(&self, now_ms: i64) -> Result<Vec<(GoalDetail, GoalTask)>> {
        self.expire_leases(now_ms, false)
    }

    /// Hub workers must be stopped before another goal can take their locks.
    pub fn expire_stale_leases_mark_only(
        &self,
        now_ms: i64,
    ) -> Result<Vec<(GoalDetail, GoalTask)>> {
        self.expire_leases(now_ms, true)
    }

    fn expire_leases(
        &self,
        now_ms: i64,
        defer_release: bool,
    ) -> Result<Vec<(GoalDetail, GoalTask)>> {
        let mut conn = self.lock_conn()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        // Match and transition in one statement. A renewal committed before
        // this transaction cannot be lost between scanning and marking.
        let sql = format!(
            "UPDATE goal_tasks SET status = 'needs_review', lease_expires_at = NULL,
             summary = 'Task lease expired without explicit flock_goal(report).', updated_at = ?1
             WHERE status = 'running' AND lease_expires_at <= ?1 RETURNING {GOAL_TASK_COLUMNS}"
        );
        let tasks = tx
            .prepare(&sql)
            .and_then(|mut stmt| {
                stmt.query_map(params![now_ms], row_to_goal_task)?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        for task in &tasks {
            // Even the standalone expiry path has no proof a loop writer exited.
            if !defer_release && task.loop_state.is_none() {
                tx.execute(
                    "DELETE FROM goal_locks WHERE task_id = ?1",
                    params![task.id],
                )
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            }
            insert_goal_event_conn(
                &tx,
                &task.goal_id,
                Some(&task.id),
                "lease_expired",
                "Task lease expired; moved to needs_review",
                now_ms,
            )?;
        }
        let mut expired = Vec::new();
        for task in tasks {
            recompute_and_update_goal_status_conn(&tx, &task.goal_id, now_ms)?;
            let detail = load_goal_detail_conn(&tx, &task.goal_id)?.ok_or_else(|| {
                FlockError::Storage("goal missing after lease expiry".to_string())
            })?;
            expired.push((detail, task));
        }
        tx.commit()
            .map_err(|e| FlockError::Storage(e.to_string()))?;
        Ok(expired)
    }

    /// Reconciles any in-flight `running` tasks left over from an unexpected daemon stop/restart.
    pub fn reconcile_running_tasks_on_boot(&self, now_ms: i64) -> Result<Vec<(GoalDetail, GoalTask)>> {
        let running_ids: Vec<String> = {
            let conn = self.lock_conn()?;
            let mut stmt = conn
                .prepare("SELECT id FROM goal_tasks WHERE status = 'running'")
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| FlockError::Storage(e.to_string()))?;
            let mut ids = Vec::new();
            for r in rows {
                ids.push(r.map_err(|e| FlockError::Storage(e.to_string()))?);
            }
            ids
        };

        let mut reconciled = Vec::new();
        for task_id in running_ids {
            if let Some(task) = self.get_goal_task(&task_id)?
                && let Some(run) = &task.loop_state
            {
                // Losing the dispatch handle is not evidence that its writer exited.
                // An exited remote worker can still deliver its scoped final result.
                if run.phase == flock_core::GoalLoopPhase::AwaitingWorker {
                    continue;
                }
                let reason = if run.phase == flock_core::GoalLoopPhase::Verifying {
                    "verification_interrupted"
                } else {
                    "shutdown_unconfirmed"
                };
                if let Some(detail) = self.interrupt_loop(
                    &task, reason, "Interrupted by restart. Workspace lock held pending exit confirmation.", now_ms,
                )? && let Some(updated) = detail.tasks.iter().find(|t| t.id == task_id).cloned() {
                    reconciled.push((detail, updated));
                }
                continue;
            }
            if let Some((detail, task, _)) = self.transition_task_and_release_lock(
                &task_id,
                &[GoalTaskStatus::Running],
                GoalTaskStatus::NeedsReview,
                Some(
                    "Interrupted by daemon restart; inspect workspace state before approving or retrying."
                        .to_string(),
                ),
                None,
                None,
                false,
                "needs_review",
                "Interrupted by daemon restart; reconciled to needs_review and released lock",
                now_ms,
            )? {
                reconciled.push((detail, task));
            }
        }

        // A pause interrupted by restart can still carry its shutdown binding.
        let mut stopped = Vec::new();
        for task in self.stopped_tasks_with_locks(i64::MAX)? {
            // A restart is not a receipt. Let the shutdown sweep retry remote cancellation.
            if task.loop_state.is_none()
                && !(task.delivery_id.is_some() && self.goal_task_was_remote(&task.id)?)
            {
                stopped.push(task);
            }
        }
        self.release_stopped_task_locks(&stopped)?;
        self.lock_conn()?.execute(
            "DELETE FROM goal_locks WHERE task_id NOT IN (SELECT id FROM goal_tasks)",
            [],
        )
        .map_err(|e| FlockError::Storage(e.to_string()))?;

        Ok(reconciled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_core::{now_unix_ms, DEFAULT_GOAL_LEASE_SECS};

    fn sample_goal_and_tasks(
        goal_id: &str,
        room_id: &str,
        workspace: &str,
        tasks_spec: Vec<(&str, &str, Vec<&str>, Option<&str>)>,
    ) -> (Room, Goal, Vec<GoalTask>, GoalEvent) {
        let now = now_unix_ms();
        let room = Room {
            id: room_id.to_string(),
            title: format!("Goal: {goal_id}"),
            archived: false,
            created_at: now,
            updated_at: now,
            goal_id: Some(goal_id.to_string()),
            summary_rev: 0,
            cloud_opt_in_peers: Vec::new(),
            members: Vec::new(),
            default_cwd: None,
            worktree_id: None,
            peer_sessions: std::collections::HashMap::new(),
            peer_models: std::collections::HashMap::new(),
            summary: None,
            authority_hub_id: None,
            authority_epoch: 0,
        };
        let goal = Goal {
            id: goal_id.to_string(),
            title: format!("Goal {goal_id}"),
            description: "Test goal".to_string(),
            acceptance: None,
            workspace_path: workspace.to_string(),
            canonical_workspace: workspace.to_string(),
            origin_peer: "claude".to_string(),
            origin_session: Some("sess-origin".to_string()),
            room_id: room_id.to_string(),
            status: GoalStatus::Active,
            callback_mode: GoalCallbackMode::Notify,
            lease_timeout_secs: DEFAULT_GOAL_LEASE_SECS,
            parent_goal_id: None,
            parent_task_id: None,
            root_goal_id: None,
            depth: 0,
            created_at: now,
            updated_at: now,
        };
        let tasks = tasks_spec
            .into_iter()
            .map(|(key, peer, deps, lock_key)| GoalTask {
                loop_state: None,
                id: format!("{goal_id}-{key}"),
                goal_id: goal_id.to_string(),
                key: key.to_string(),
                title: format!("Task {key}"),
                instruction: format!("Do {key}"),
                assignee_peer: peer.to_string(),
                blocked_by: deps.into_iter().map(str::to_string).collect(),
                workspace_path: None,
                projection: None,
                lock_key: lock_key.map(str::to_string),
                blocked_by_lock_holder: None,
                verify_cmd: None,
                model: None,
                status: GoalTaskStatus::Pending,
                completion_source: None,
                approved_by: None,
                summary: None,
                question: None,
                pending_answer: None,
                verify_output: None,
                worker_session_id: None,
                dispatch_message_id: None,
                delivery_id: None,
                attempt: 0,
                retry_count: 0,
                started_at: None,
                lease_expires_at: None,
                created_at: now,
                updated_at: now,
            })
            .collect();
        let ev = GoalEvent {
            id: format!("gevt-{goal_id}-init"),
            goal_id: goal_id.to_string(),
            task_id: None,
            kind: "created".to_string(),
            detail: "created".to_string(),
            created_at: now,
        };
        (room, goal, tasks, ev)
    }

    #[test]
    fn paused_ancestor_blocks_advancing_but_not_interrupting_a_loop() {
        let store = FlockStore::open_in_memory().unwrap();
        let (room, parent, tasks, event) = sample_goal_and_tasks("parent", "p", "/p", vec![]);
        store.create_goal_with_tasks(&room, &parent, &tasks, &event).unwrap();
        let (room, mut child, mut tasks, event) =
            sample_goal_and_tasks("child", "c", "/c", vec![("job", "dsh", vec![], None)]);
        child.parent_goal_id = Some(parent.id.clone());
        let mut run = flock_core::GoalLoopState::default();
        run.config.enabled = true;
        tasks[0].loop_state = Some(run);
        store.create_goal_with_tasks(&room, &child, &tasks, &event).unwrap();
        let now = now_unix_ms();
        let (_, task, _) = store.claim_next_ready_tasks(now, 1).unwrap().pop().unwrap();
        // Model a running child whose ancestor is already disabled.
        store.lock_conn().unwrap()
            .execute("UPDATE goals SET status='paused' WHERE id=?1", [&parent.id])
            .unwrap();
        let run = task.loop_state.as_ref().unwrap();
        assert!(store.finish_loop_round(&task, run, None, None, now).is_err());
        let stopped = store.interrupt_loop(&task, "budget_duration", "expired", now)
            .unwrap().unwrap();
        assert_eq!(stopped.tasks[0].status, GoalTaskStatus::NeedsReview);
        assert_eq!(stopped.tasks[0].attempt, task.attempt);
        assert!(store.find_held_lock_by_task(&task.id).unwrap().is_some());
    }

    #[test]
    fn stopped_lock_recovery_is_age_and_attempt_scoped() {
        let store = FlockStore::open_in_memory().unwrap();
        let (room, goal, tasks, event) = sample_goal_and_tasks(
            "paused",
            "room",
            "/work",
            vec![("job", "dsh", vec![], None)],
        );
        store
            .create_goal_with_tasks(&room, &goal, &tasks, &event)
            .unwrap();
        let id = &tasks[0].id;
        let now = now_unix_ms();
        store.claim_next_ready_tasks(now, 1).unwrap();
        store
            .record_attempt_binding(id, Some(1), Some("session"), None, Some("submitted"))
            .unwrap()
            .unwrap();
        assert!(store.stopped_tasks_with_locks(i64::MAX).unwrap().is_empty());
        store
            .control_goal_tree_mark_only(&goal.id, "pause", None, now)
            .unwrap();
        assert!(store.stopped_tasks_with_locks(now - 1).unwrap().is_empty());
        let stopped = store.stopped_tasks_with_locks(now).unwrap();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].delivery_id.as_deref(), Some("submitted"));
        store
            .control_goal_tree_mark_only(&goal.id, "resume", None, now + 1)
            .unwrap();
        assert!(store.claim_next_ready_tasks(now + 2, 1).unwrap().is_empty());
        store.release_stopped_task_locks(&stopped).unwrap();
        let (_, next, _) = store
            .claim_next_ready_tasks(now + 3, 1)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(next.attempt, 2);
        assert!(next.worker_session_id.is_none() && next.delivery_id.is_none());
        // A report can observe an unbound task just before dispatch binds.
        store
            .record_attempt_binding(id, Some(2), Some("current"), None, Some("submitted"))
            .unwrap()
            .unwrap();
        assert!(
            store
                .record_attempt_binding(id, Some(2), Some("previous"), None, None)
                .unwrap()
                .is_none()
        );
        store
            .record_stopped_attempt_delivery(id, 1, Some("previous"), "late")
            .unwrap();
        let current = store.get_goal_task(id).unwrap().unwrap();
        assert_eq!(current.worker_session_id.as_deref(), Some("current"));
        assert_eq!(current.delivery_id.as_deref(), Some("submitted"));
        store.release_stopped_task_locks(&stopped).unwrap();
        assert!(store.find_held_lock_by_task(id).unwrap().is_some());
    }

    #[test]
    fn boot_clears_paused_binding_and_unblocks_another_goal() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (room, goal, tasks, event) =
            sample_goal_and_tasks("first", "one", "/work", vec![("job", "dsh", vec![], None)]);
        store
            .create_goal_with_tasks(&room, &goal, &tasks, &event)
            .unwrap();
        store.claim_next_ready_tasks(now, 1).unwrap();
        let id = &tasks[0].id;
        store
            .record_attempt_binding(id, Some(1), Some("previous"), None, Some("submitted"))
            .unwrap()
            .unwrap();
        store
            .control_goal_tree_mark_only(&goal.id, "pause", None, now)
            .unwrap();
        let (room, other, tasks, event) =
            sample_goal_and_tasks("second", "two", "/work", vec![("job", "dsh", vec![], None)]);
        store
            .create_goal_with_tasks(&room, &other, &tasks, &event)
            .unwrap();
        assert!(store.claim_next_ready_tasks(now, 1).unwrap().is_empty());
        store.reconcile_running_tasks_on_boot(now).unwrap();
        let paused = store.get_goal_task(id).unwrap().unwrap();
        assert!(paused.worker_session_id.is_none() && paused.delivery_id.is_none());
        assert_eq!(
            store.claim_next_ready_tasks(now, 1).unwrap()[0].0.id,
            other.id
        );
    }

    #[test]
    fn cross_goal_locks_serialize_same_workspace_and_parallelize_distinct_locks() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();

        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g1",
            "room-g1",
            "/repo/a",
            vec![
                ("a", "claude", vec![], Some("workspace:/repo/a")),
                ("b", "chatgpt", vec!["a"], Some("workspace:/repo/a")),
            ],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();

        let (r2, g2, t2, e2) = sample_goal_and_tasks(
            "g2",
            "room-g2",
            "/repo/a",
            vec![
                ("c", "grok", vec![], Some("workspace:/repo/a")),
                ("d", "dsh", vec![], Some("workspace:/repo/a::docs")),
            ],
        );
        store.create_goal_with_tasks(&r2, &g2, &t2, &e2).unwrap();

        // First claim: g1-a holds workspace:/repo/a, so g2-c is blocked by cross-goal lock,
        // while g2-d with distinct lock_key runs in parallel!
        let claimed = store.claim_next_ready_tasks(now, 10).unwrap();
        let claimed_ids: Vec<&str> = claimed.iter().map(|(_, t, _)| t.id.as_str()).collect();
        assert_eq!(claimed_ids, vec!["g1-a", "g2-d"]);

        // Transition g1-a to needs_input -> releases lock -> g2-c can now claim!
        store
            .transition_task_and_release_lock(
                "g1-a",
                &[GoalTaskStatus::Running],
                GoalTaskStatus::NeedsInput,
                None,
                Some("Which port?".to_string()),
                None,
                false,
                "needs_input",
                "Asked question",
                now + 10,
            )
            .unwrap()
            .unwrap();

        let claimed2 = store.claim_next_ready_tasks(now + 20, 10).unwrap();
        assert_eq!(claimed2.len(), 1);
        assert_eq!(claimed2[0].1.id, "g2-c");
        // Downstream g1-b remains pending because g1-a is not Done
        let g1_detail = store.get_goal_detail("g1").unwrap().unwrap();
        assert_eq!(g1_detail.goal.status, GoalStatus::NeedsAttention);
        assert_eq!(g1_detail.tasks[1].status, GoalTaskStatus::Pending);
    }

    #[test]
    fn needs_review_releases_lock_keeps_downstream_blocked_until_approve() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g1",
            "room-g1",
            "/repo/a",
            vec![
                ("a", "claude", vec![], Some("workspace:/repo/a")),
                ("b", "chatgpt", vec!["a"], Some("workspace:/repo/a")),
            ],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();
        let claimed = store.claim_next_ready_tasks(now, 4).unwrap();
        assert_eq!(claimed.len(), 1);

        // Simulate lease expiration -> needs_review, lock released, downstream b still blocked
        let expired = store.expire_stale_leases(now + 1_000_000).unwrap();
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].1.status, GoalTaskStatus::NeedsReview);
        assert!(store.claim_next_ready_tasks(now + 1_000_100, 4).unwrap().is_empty());

        // Approve a -> done -> downstream b claims!
        let approved = store
            .approve_goal_or_task("g1", Some("g1-a"), now + 1_000_200)
            .unwrap();
        assert_eq!(approved.goal.status, GoalStatus::Active);
        assert_eq!(approved.tasks[0].status, GoalTaskStatus::Done);

        let claimed_next = store.claim_next_ready_tasks(now + 1_000_300, 4).unwrap();
        assert_eq!(claimed_next.len(), 1);
        assert_eq!(claimed_next[0].1.id, "g1-b");
        assert_eq!(claimed_next[0].2.len(), 1); // upstream summary passed
        assert_eq!(claimed_next[0].2[0].id, "g1-a");
    }

    #[test]
    fn boot_reconciliation_and_cancel_ignore_late_reports() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g1",
            "room-g1",
            "/repo/a",
            vec![("a", "claude", vec![], Some("workspace:/repo/a"))],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();
        store.claim_next_ready_tasks(now, 4).unwrap();

        // Daemon restart reconciliation
        let reconciled = store.reconcile_running_tasks_on_boot(now + 50).unwrap();
        assert_eq!(reconciled.len(), 1);
        assert_eq!(reconciled[0].1.status, GoalTaskStatus::NeedsReview);

        // Retry then cancel -> late report ignored
        store.retry_task("g1", "g1-a", now + 60).unwrap();
        store.claim_next_ready_tasks(now + 70, 4).unwrap();
        let (cancelled_detail, prev_running) = store.cancel_goal("g1", Some("abort"), now + 80).unwrap();
        assert_eq!(cancelled_detail.goal.status, GoalStatus::Cancelled);
        assert_eq!(prev_running.len(), 1);

        let late = store
            .transition_task_and_release_lock(
                "g1-a",
                &[GoalTaskStatus::Running],
                GoalTaskStatus::Done,
                Some("late done".to_string()),
                None,
                None,
                true,
                "reported",
                "late",
                now + 90,
            )
            .unwrap();
        assert!(late.is_none());
    }

    #[test]
    fn approve_goal_without_verify_clears_verify_cmds_and_activates() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (r1, mut g1, mut t1, e1) = sample_goal_and_tasks(
            "g-skip",
            "room-g-skip",
            "/repo/skip",
            vec![("a", "claude", vec![], Some("workspace:/repo/skip"))],
        );
        g1.status = GoalStatus::PendingApproval;
        t1[0].verify_cmd = Some("echo hi".to_string());
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();

        let activated = store
            .approve_goal_without_verify("g-skip", now + 10)
            .unwrap();
        assert_eq!(activated.goal.status, GoalStatus::Active);
        assert_eq!(activated.tasks[0].verify_cmd, None);
        assert!(activated
            .recent_events
            .iter()
            .any(|ev| ev.kind == "approved_without_verify"));

        let err = store
            .approve_goal_without_verify("g-skip", now + 20)
            .unwrap_err();
        assert!(matches!(err, FlockError::InvalidRequest(_)));
    }

    #[test]
    fn room_goal_preserves_conversation_and_rejects_duplicate_or_non_member() {
        let store = FlockStore::open_in_memory().unwrap();
        let room = store.create_room(Some("Planning"), &["codex".into()], Some("/repo"), None).unwrap();
        let message = flock_core::ChatMessage {
            id: "previous".into(), room_id: room.id.clone(), from_peer: "human".into(),
            content: "Keep this history".into(), created_at: now_unix_ms(), from_session: None,
            reply_to: None, hop_count: 0, attachments: vec![], token_usage: None,
        };
        store.insert_message(&message).unwrap();
        let (_, goal, tasks, event) = sample_goal_and_tasks(
            "attached", &room.id, "/repo", vec![("a", "codex", vec![], None)],
        );
        let mut invalid = tasks.clone();
        invalid[0].assignee_peer = "other".into();
        assert!(store.create_goal_in_room(&goal, &invalid, &event).is_err());
        store.create_goal_in_room(&goal, &tasks, &event).unwrap();
        let (_, other, more, next) = sample_goal_and_tasks(
            "other", &room.id, "/repo", vec![("b", "codex", vec![], None)],
        );
        assert!(store.create_goal_in_room(&other, &more, &next).is_err());
        assert_eq!(store.get_room(&room.id).unwrap().unwrap().goal_id, Some(goal.id.clone()));
        store.cancel_goal(&goal.id, None, now_unix_ms()).unwrap();
        store.delete_goal(&goal.id).unwrap();
        let retained = store.get_room(&room.id).unwrap().unwrap();
        assert_eq!(retained.goal_id, None);
        assert_eq!(retained.members, room.members);
        assert_eq!(retained.title, room.title);
        assert_eq!(retained.default_cwd, room.default_cwd);
        assert_eq!(store.list_room_messages(&room.id, 10).unwrap(), vec![message]);
        store.create_goal_in_room(&other, &more, &next).unwrap();
    }

    #[test]
    fn delete_goal_rejects_active_and_deletes_terminal() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g-del",
            "room-g-del",
            "/repo/del",
            vec![("a", "claude", vec![], Some("workspace:/repo/del"))],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();

        let err = store.delete_goal("g-del").unwrap_err();
        assert!(matches!(err, FlockError::InvalidRequest(_)));

        store.cancel_goal("g-del", Some("done testing"), now + 10).unwrap();
        let deleted_room = store.delete_goal("g-del").unwrap();
        assert_eq!(deleted_room.as_deref(), Some("room-g-del"));
        assert!(store.get_goal_detail("g-del").unwrap().is_none());

        assert!(store.get_room("room-g-del").unwrap().is_none());
        assert_eq!(store.delete_goal("g-del").unwrap(), None);
    }

    #[test]
    fn goal_status_reaches_failed_and_retry_clears_dirty_context() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g-fail",
            "room-g-fail",
            "/repo/fail",
            vec![
                ("a", "claude", vec![], Some("workspace:/repo/fail")),
                ("b", "chatgpt", vec!["a"], Some("workspace:/repo/fail")),
            ],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();
        store.claim_next_ready_tasks(now, 4).unwrap();
        store
            .record_task_dispatch_binding("g-fail-a", Some("sess-dirty-1"), Some("msg-1"), Some("del-1"))
            .unwrap();

        // Fail upstream task a -> downstream b is transitively blocked by failed a -> Goal becomes Failed!
        let (detail, _, _) = store
            .transition_task_and_release_lock(
                "g-fail-a",
                &[GoalTaskStatus::Running],
                GoalTaskStatus::Failed,
                Some("context exploded".to_string()),
                None,
                Some("exit 1".to_string()),
                false,
                "failed",
                "task a failed",
                now + 10,
            )
            .unwrap()
            .unwrap();
        assert_eq!(detail.goal.status, GoalStatus::Failed);

        // Failed goal can be retried, which clears dirty summary/session/verify_output and revives goal to Active
        let retried = store.retry_task("g-fail", "g-fail-a", now + 20).unwrap();
        assert_eq!(retried.goal.status, GoalStatus::Active);
        assert_eq!(retried.tasks[0].status, GoalTaskStatus::Pending);
        assert_eq!(retried.tasks[0].retry_count, 1);
        assert_eq!(retried.tasks[0].summary, None);
        assert_eq!(retried.tasks[0].pending_answer, None);
        assert_eq!(retried.tasks[0].worker_session_id, None);
        assert_eq!(retried.tasks[0].verify_output, None);

        // Fail again and verify Failed goal can be deleted directly without cancelling first
        store.claim_next_ready_tasks(now + 30, 4).unwrap();
        store
            .transition_task_and_release_lock(
                "g-fail-a",
                &[GoalTaskStatus::Running],
                GoalTaskStatus::Failed,
                Some("still failed".to_string()),
                None,
                None,
                true,
                "failed",
                "failed again",
                now + 40,
            )
            .unwrap();
        assert_eq!(
            store.get_goal_detail("g-fail").unwrap().unwrap().goal.status,
            GoalStatus::Failed
        );
        assert_eq!(
            store.delete_goal("g-fail").unwrap().as_deref(),
            Some("room-g-fail")
        );
    }

    #[test]
    fn batched_list_goal_details_event_pagination_lease_extension_and_mark_only_cancel() {
        let store = FlockStore::open_in_memory().unwrap();
        let now = now_unix_ms();
        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g-batch-1",
            "room-gb1",
            "/repo/b1",
            vec![("a", "claude", vec![], Some("workspace:/repo/b1"))],
        );
        let (r2, g2, t2, e2) = sample_goal_and_tasks(
            "g-batch-2",
            "room-gb2",
            "/repo/b2",
            vec![("x", "chatgpt", vec![], Some("workspace:/repo/b2"))],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();
        store.create_goal_with_tasks(&r2, &g2, &t2, &e2).unwrap();

        let page1 = store.list_goal_details_paged(None, Some(1), Some(0)).unwrap();
        let page2 = store.list_goal_details_paged(None, Some(1), Some(1)).unwrap();
        assert_eq!(page1.len(), 1);
        assert_eq!(page2.len(), 1);
        assert_ne!(page1[0].goal.id, page2[0].goal.id);

        // Claim and test lease extension
        let claimed = store.claim_next_ready_tasks(now, 4).unwrap();
        assert_eq!(claimed.len(), 2);
        let extended = store
            .extend_task_lease("g-batch-1-a", now + 5_000_000, now + 10)
            .unwrap();
        assert!(extended);
        assert!(store.expire_stale_leases(now + 2_000_000).unwrap().iter().all(|(_, t)| t.id != "g-batch-1-a"));

        // Mark-only cancel retains lock until explicit release_goal_locks
        let (cancelled, prev_running) = store
            .cancel_goal_mark_only("g-batch-1", Some("stop"), now + 20)
            .unwrap();
        assert_eq!(cancelled.goal.status, GoalStatus::Cancelled);
        assert_eq!(prev_running.len(), 1);

        let (r3, g3, t3, e3) = sample_goal_and_tasks(
            "g-batch-3",
            "room-gb3",
            "/repo/b1",
            vec![("c", "claude", vec![], Some("workspace:/repo/b1"))],
        );
        store.create_goal_with_tasks(&r3, &g3, &t3, &e3).unwrap();
        // Lock still held by g-batch-1 -> g-batch-3 cannot claim yet
        assert!(store.claim_next_ready_tasks(now + 30, 4).unwrap().is_empty());
        // Release lock -> g-batch-3 claims immediately
        assert_eq!(store.release_goal_locks("g-batch-1").unwrap(), 1);
        let claimed3 = store.claim_next_ready_tasks(now + 40, 4).unwrap();
        assert_eq!(claimed3.len(), 1);
        assert_eq!(claimed3[0].0.id, "g-batch-3");

        // Paginated events
        let (events, total) = store.list_goal_events("g-batch-1", 1, 0).unwrap().unwrap();
        assert_eq!(events.len(), 1);
        assert!(total >= 3);
    }

    #[test]
    fn same_millisecond_room_messages_preserve_insertion_order_and_chatgpt_codex_alias_backfills() {
        let tmp = tempfile::tempdir().unwrap();
        // Seed an older peers.toml where chatgpt has no aliases
        std::fs::write(
            tmp.path().join("peers.toml"),
            r#"
[[peers]]
id = "chatgpt"
display_name = "ChatGPT"
harness_kind = "chatgpt"
capabilities = ["coding"]
description = "ChatGPT"
[peers.endpoint]
kind = "local"
"#,
        )
        .unwrap();
        let store = FlockStore::open(tmp.path()).unwrap();
        let resolved = store.resolve_peer("codex").unwrap().expect("codex alias should resolve to chatgpt");
        assert_eq!(resolved.id, "chatgpt");
        assert!(resolved.aliases.iter().any(|a| a == "codex"));

        // Same-millisecond room messages preserve insertion order
        let ts = now_unix_ms();
        let room = store
            .ensure_room(Some("room-same-ms"), Some("Same MS"))
            .unwrap();
        for (id, text) in [("msg-z", "first"), ("msg-a", "second"), ("msg-m", "third")] {
            store
                .insert_message(&flock_core::ChatMessage {
                    id: id.to_string(),
                    room_id: room.id.clone(),
                    from_peer: "flock-goal".to_string(),
                    from_session: None,
                    content: text.to_string(),
                    reply_to: None,
                    hop_count: 0,
                    attachments: Vec::new(),
                    created_at: ts,
                    token_usage: None,
                })
                .unwrap();
        }
        let ordered = store.list_room_messages(&room.id, 10).unwrap();
        let texts: Vec<&str> = ordered.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(texts, vec!["first", "second", "third"]);
    }

    #[test]
    fn migrates_legacy_windows_verbatim_workspace_and_lock_keys_on_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let store = FlockStore::open(tmp.path()).unwrap();
        let now = now_unix_ms();
        let (r1, g1, t1, e1) = sample_goal_and_tasks(
            "g-win-legacy",
            "room-win-legacy",
            r"\\?\C:\Users\cc\Desktop\smoke",
            vec![(
                "a",
                "claude",
                vec![],
                Some(r"workspace:\\?\C:\Users\cc\Desktop\smoke"),
            )],
        );
        store.create_goal_with_tasks(&r1, &g1, &t1, &e1).unwrap();
        store.claim_next_ready_tasks(now + 1, 2).unwrap();
        drop(store);

        // Re-opening runs `migrate_legacy_windows_verbatim_goal_paths`
        let reopened = FlockStore::open(tmp.path()).unwrap();
        let detail = reopened.get_goal_detail("g-win-legacy").unwrap().unwrap();
        assert_eq!(detail.goal.canonical_workspace, r"C:\Users\cc\Desktop\smoke");
        assert_eq!(
            detail.tasks[0].lock_key.as_deref(),
            Some(r"workspace:C:\Users\cc\Desktop\smoke")
        );

        // A new goal with normalized lock key MUST collide with the migrated active lock
        let (r2, g2, t2, e2) = sample_goal_and_tasks(
            "g-win-new",
            "room-win-new",
            r"C:\Users\cc\Desktop\smoke",
            vec![("b", "chatgpt", vec![], Some(r"workspace:C:\Users\cc\Desktop\smoke"))],
        );
        reopened.create_goal_with_tasks(&r2, &g2, &t2, &e2).unwrap();
        let claimed = reopened.claim_next_ready_tasks(now + 2, 4).unwrap();
        assert!(
            claimed.is_empty(),
            "new normalized task must wait on migrated legacy lock"
        );
    }
}
