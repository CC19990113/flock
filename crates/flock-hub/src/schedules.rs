use crate::{HubState, routes::ApiResult};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use flock_core::{
    CreateScheduleRequest, FlockError, HarnessKind, PeerEndpoint, Result, Room,
    ScheduleDeletedPayload, ScheduleRoomMode, ScheduleRunRecord, ScheduleRunStatus,
    ScheduleTrigger, ScheduledTask, SendMessageRequest, SessionStrategy, TargetRoute,
    UpdateScheduleRequest, WsUiEvent, now_unix_ms,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

fn schedule_id(raw: &str) -> Result<&str> {
    let id = raw.trim();
    if matches!(id, "" | "." | "..") || id.contains(['/', '\\']) || raw.contains(char::is_control) {
        return Err(FlockError::InvalidRequest("invalid schedule id".into()));
    }
    Ok(id)
}

fn require_schedule(state: &HubState, id: &str) -> Result<ScheduledTask> {
    state
        .store
        .get_schedule(id)?
        .ok_or_else(|| FlockError::NotFound(format!("schedule {id}")))
}

// Keep the same mutex for all waiters. Drop idle entries, including lookups of
// missing IDs, without holding the map lock across SQLite calls or awaits.
struct ScheduleGuard<'a> {
    state: &'a HubState,
    id: &'a str,
    _guard: tokio::sync::OwnedMutexGuard<()>,
}

async fn lock_schedule<'a>(state: &'a HubState, id: &'a str) -> ScheduleGuard<'a> {
    let mutex = state
        .schedule_locks
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(id.to_owned())
        .or_default()
        .clone();
    ScheduleGuard {
        state,
        id,
        _guard: mutex.lock_owned().await,
    }
}

impl Drop for ScheduleGuard<'_> {
    fn drop(&mut self) {
        let mut locks = self
            .state
            .schedule_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Only the map and our owned guard still reference this mutex.
        if locks
            .get(self.id)
            .is_some_and(|mutex| Arc::strong_count(mutex) == 2)
        {
            locks.remove(self.id);
        }
    }
}

pub(crate) fn create_schedule_op(
    state: &HubState,
    req: &CreateScheduleRequest,
) -> Result<ScheduledTask> {
    let schedule = state.store.create_schedule(req, now_unix_ms())?;
    state.broadcast_ui(WsUiEvent::ScheduleUpdated(schedule.clone()));
    state.schedule_notify.notify_one();
    Ok(schedule)
}

pub(crate) fn list_schedules_op(state: &HubState) -> Result<Value> {
    Ok(json!({"schedules": state.store.list_schedules()?}))
}

fn run_limit(limit: Option<usize>) -> Result<usize> {
    match limit {
        Some(0) => Err(FlockError::InvalidRequest(
            "limit must be at least 1".into(),
        )),
        _ => Ok(limit.unwrap_or(50)),
    }
}

pub(crate) fn get_schedule_op(state: &HubState, id: &str, limit: Option<usize>) -> Result<Value> {
    let id = schedule_id(id)?;
    let schedule = require_schedule(state, id)?;
    let recent_runs = state.store.list_schedule_runs(id, run_limit(limit)?)?;
    Ok(json!({"schedule":schedule, "recent_runs":recent_runs}))
}

pub(crate) fn list_schedule_runs_op(
    state: &HubState,
    id: &str,
    limit: Option<usize>,
) -> Result<Value> {
    let id = schedule_id(id)?;
    require_schedule(state, id)?;
    Ok(json!({"runs":state.store.list_schedule_runs(id, run_limit(limit)?)?}))
}

pub(crate) async fn update_schedule_op(
    state: &HubState,
    id: &str,
    req: &UpdateScheduleRequest,
) -> Result<ScheduledTask> {
    let id = schedule_id(id)?;
    if req == &UpdateScheduleRequest::default() {
        return Err(FlockError::InvalidRequest("empty schedule update".into()));
    }
    let _guard = lock_schedule(state, id).await;
    let schedule = state.store.update_schedule(id, req, now_unix_ms())?;
    state.broadcast_ui(WsUiEvent::ScheduleUpdated(schedule.clone()));
    state.schedule_notify.notify_one();
    Ok(schedule)
}

pub(crate) async fn delete_schedule_op(state: &HubState, id: &str) -> Result<Value> {
    let id = schedule_id(id)?;
    let _guard = lock_schedule(state, id).await;
    if !state.store.delete_schedule(id)? {
        return Err(FlockError::NotFound(format!("schedule {id}")));
    }
    state.broadcast_ui(WsUiEvent::ScheduleDeleted(ScheduleDeletedPayload {
        id: id.to_owned(),
    }));
    state.schedule_notify.notify_one();
    Ok(json!({"deleted":true, "id":id}))
}

#[derive(Deserialize)]
pub(crate) struct RunsQuery {
    limit: Option<usize>,
}

pub(crate) async fn create_schedule(
    State(state): State<Arc<HubState>>,
    Json(req): Json<CreateScheduleRequest>,
) -> ApiResult<ScheduledTask> {
    Ok(Json(create_schedule_op(&state, &req)?))
}

pub(crate) async fn list_schedules(State(state): State<Arc<HubState>>) -> ApiResult<Value> {
    Ok(Json(list_schedules_op(&state)?))
}

pub(crate) async fn get_schedule(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<Value> {
    Ok(Json(get_schedule_op(&state, &id, q.limit)?))
}

pub(crate) async fn list_schedule_runs(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<Value> {
    Ok(Json(list_schedule_runs_op(&state, &id, q.limit)?))
}

pub(crate) async fn update_schedule(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
    Json(req): Json<UpdateScheduleRequest>,
) -> ApiResult<ScheduledTask> {
    Ok(Json(update_schedule_op(&state, &id, &req).await?))
}

pub(crate) async fn delete_schedule(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
) -> ApiResult<Value> {
    Ok(Json(delete_schedule_op(&state, &id).await?))
}

fn prepare_target(
    state: &HubState,
    mut target: TargetRoute,
    room: Option<&Room>,
    default_cwd: Option<&str>,
) -> std::result::Result<TargetRoute, String> {
    let id = target.peer_id.trim();
    if id.is_empty() || id.eq_ignore_ascii_case("human") {
        return Err(format!("invalid schedule target '{id}'"));
    }
    let peer = state
        .store
        .resolve_peer(id)
        .map_err(|err| err.to_string())?
        .ok_or_else(|| format!("unknown peer '{id}'"))?;
    if !peer.permissions.can_be_called {
        return Err(format!("peer '{}' has can_be_called=false", peer.id));
    }
    // The queue checks these permissions after ensuring a room. Check them
    // here too so a denied route cannot reject the rest of the batch.
    match &mut target.session_strategy {
        SessionStrategy::New { cwd, .. } => {
            if !peer.permissions.allow_new_session {
                return Err(format!("peer '{}' disallows new sessions", peer.id));
            }
            if cwd.as_deref().is_none_or(|s| s.trim().is_empty()) {
                *cwd = default_cwd
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
        }
        SessionStrategy::Existing { session_id, .. } => {
            if !peer.permissions.allow_reuse_session {
                return Err(format!("peer '{}' disallows session reuse", peer.id));
            }
            if peer.harness_kind == HarnessKind::Antigravity
                && !flock_core::antigravity::validate_session_id(session_id)
            {
                return Err(format!(
                    "invalid Antigravity session ID for peer '{}'",
                    peer.id
                ));
            }
        }
        SessionStrategy::Auto => {}
    }
    if matches!(peer.endpoint, PeerEndpoint::CloudPull { .. })
        && !room.is_some_and(|r| r.cloud_opt_in_peers.contains(&peer.id))
    {
        return Err(format!(
            "room has not opted in for cloud peer '{}'",
            peer.id
        ));
    }
    target.peer_id = peer.id;
    Ok(target)
}

async fn dispatch(
    state: &Arc<HubState>,
    schedule: &ScheduledTask,
    run: &mut ScheduleRunRecord,
) -> Result<()> {
    let room = match (&schedule.room_mode, &schedule.room_id) {
        (ScheduleRoomMode::ReuseBoundRoom, Some(id)) => {
            state.store.get_room(id)?.filter(|room| !room.archived)
        }
        _ => None,
    };
    run.room_id = room.as_ref().map(|room| room.id.clone());
    let mut errors = Vec::new();
    let mut targets = Vec::new();
    for target in &schedule.targets {
        match prepare_target(
            state,
            target.clone(),
            room.as_ref(),
            schedule.default_cwd.as_deref(),
        ) {
            Ok(target) => targets.push(target),
            Err(error) => errors.push(error),
        }
    }
    if !targets.is_empty() {
        let req = SendMessageRequest {
            from_peer: Some("human".into()),
            from_session: None,
            room_id: run.room_id.clone(),
            room_title: Some(schedule.name.clone()),
            targets,
            content: schedule.prompt.clone(),
            reply_to: None,
            attachments: None,
        };
        match crate::queue::validate_and_enqueue(state, req).await {
            Ok(resp) => {
                run.room_id = Some(resp.room_id);
                run.message_id = Some(resp.message_id);
                run.delivery_ids = resp.deliveries.into_iter().map(|d| d.id).collect();
                run.dispatched_count = run.delivery_ids.len();
            }
            Err(err) => errors.push(err.to_string()),
        }
    }
    run.status = if run.dispatched_count == 0 {
        ScheduleRunStatus::Failed
    } else if !errors.is_empty() || run.dispatched_count < run.target_count {
        ScheduleRunStatus::Partial
    } else {
        ScheduleRunStatus::Succeeded
    };
    if run.dispatched_count > 0 && run.dispatched_count < run.target_count && errors.is_empty() {
        errors.push(format!(
            "dispatched {} of {} targets (duplicate route collapsed by queue)",
            run.dispatched_count, run.target_count
        ));
    }
    run.error = (!errors.is_empty()).then(|| errors.join("; "));
    Ok(())
}

#[derive(serde::Serialize)]
pub(crate) struct ScheduleRun {
    schedule: ScheduledTask,
    run: ScheduleRunRecord,
}

async fn execute_locked(
    state: &Arc<HubState>,
    schedule: ScheduledTask,
    manual: bool,
) -> Result<ScheduleRun> {
    // The hub can fall asleep while a due task waits for its execution lock.
    if state.is_sleeping() {
        state.wake_from_sleep().await;
    }
    let now_ms = now_unix_ms();
    let next = if manual {
        schedule.next_run_at
    } else {
        schedule.trigger.next_run_after(now_ms)?
    };
    let disable = !manual && matches!(schedule.trigger, ScheduleTrigger::Once { .. });
    let mut run = ScheduleRunRecord {
        id: String::new(),
        schedule_id: schedule.id.clone(),
        triggered_at: now_ms,
        manual,
        status: ScheduleRunStatus::Failed,
        room_id: None,
        message_id: None,
        target_count: schedule.targets.len(),
        dispatched_count: 0,
        delivery_ids: Vec::new(),
        error: None,
    };
    if state.store.is_paused()? {
        run.status = ScheduleRunStatus::SkippedPaused;
        run.error = Some("skipped: hub is paused".into());
    } else {
        dispatch(state, &schedule, &mut run).await?;
    }
    let room_id_update = (schedule.room_mode == ScheduleRoomMode::ReuseBoundRoom
        && run.message_id.is_some()
        && run.room_id != schedule.room_id)
        .then_some(run.room_id.as_deref());
    let (schedule, run) =
        state
            .store
            .record_schedule_run(&run, next, room_id_update, disable, now_ms)?;
    state.broadcast_ui(WsUiEvent::ScheduleUpdated(schedule.clone()));
    state.broadcast_ui(WsUiEvent::ScheduleRunRecorded(run.clone()));
    if manual {
        state.schedule_notify.notify_one();
    }
    Ok(ScheduleRun { schedule, run })
}

pub(crate) async fn run_schedule_now_op(state: &Arc<HubState>, id: &str) -> Result<ScheduleRun> {
    let id = schedule_id(id)?;
    let _guard = lock_schedule(state, id).await;
    let schedule = require_schedule(state, id)?;
    execute_locked(state, schedule, true).await
}

pub(crate) async fn run_schedule_now(
    State(state): State<Arc<HubState>>,
    Path(id): Path<String>,
) -> ApiResult<ScheduleRun> {
    Ok(Json(run_schedule_now_op(&state, &id).await?))
}

async fn run_due(state: &Arc<HubState>, id: &str) -> Result<()> {
    let _guard = lock_schedule(state, id).await;
    let Some(schedule) = state.store.get_schedule(id)? else {
        return Ok(());
    };
    let now = now_unix_ms();
    if schedule.enabled && schedule.next_run_at.is_some_and(|t| t <= now) {
        execute_locked(state, schedule, false).await?;
    }
    Ok(())
}

const MAX_SLEEP: Duration = Duration::from_secs(30);

async fn scheduler_tick(state: &Arc<HubState>) -> Result<Duration> {
    let due = state.store.list_due_schedules(now_unix_ms(), 64)?;
    if !due.is_empty() && state.is_sleeping() {
        state.wake_from_sleep().await;
    }
    let mut failed = false;
    for task in due {
        if let Err(error) = run_due(state, &task.id).await {
            tracing::warn!(schedule_id = %task.id, %error, "schedule execution failed");
            failed = true;
        }
    }
    if failed {
        // A failed store operation may leave an overdue row at the head of the index.
        return Ok(Duration::from_secs(1));
    }
    // The due query orders enabled tasks by next_run_at. Look ahead without
    // loading every schedule's prompt and target list on each notification.
    let earliest = state
        .store
        .list_due_schedules(i64::MAX, 1)?
        .first()
        .and_then(|task| task.next_run_at);
    Ok(earliest.map_or(MAX_SLEEP, |next| {
        Duration::from_millis(next.saturating_sub(now_unix_ms()).max(0) as u64).min(MAX_SLEEP)
    }))
}

pub fn spawn_scheduler(state: Arc<HubState>) {
    tokio::spawn(async move {
        loop {
            let delay = scheduler_tick(&state).await.unwrap_or_else(|error| {
                tracing::warn!(%error, "schedule scan failed");
                Duration::from_secs(1)
            });
            tokio::select! {
                _ = state.schedule_notify.notified() => {}
                _ = tokio::time::sleep(delay) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use flock_store::FlockStore;

    fn fixture() -> Arc<HubState> {
        HubState::new(FlockStore::open_in_memory().unwrap())
    }

    #[tokio::test]
    async fn wake_notifies_scheduler_only_on_transition_from_sleep() {
        let state = fixture();
        state.enter_sleep(true).await.unwrap();
        state.wake_from_sleep().await;
        assert!(futures_util::poll!(std::pin::pin!(state.schedule_notify.notified())).is_ready());
        state.wake_from_sleep().await;
        assert!(futures_util::poll!(std::pin::pin!(state.schedule_notify.notified())).is_pending());
    }

    #[tokio::test]
    async fn background_worker_rechecks_edits_and_deletes_after_waiting_for_lock() {
        let state = fixture();
        let first = overdue(&state, json!({"kind":"once","run_at_ms":1}));
        let second = overdue(&state, json!({"kind":"once","run_at_ms":2}));
        let held = lock_schedule(&state, &first.id).await;
        let tick = scheduler_tick(&state);
        tokio::pin!(tick);
        assert!(futures_util::poll!(&mut tick).is_pending());
        // The worker has read its batch. Disable the first task and remove the
        // second before it gets the lock, simulating a concurrent editor.
        state
            .store
            .update_schedule(
                &first.id,
                &UpdateScheduleRequest {
                    enabled: Some(false),
                    ..Default::default()
                },
                now_unix_ms(),
            )
            .unwrap();
        delete_schedule_op(&state, &second.id).await.unwrap();
        drop(held);
        assert_eq!(tick.await.unwrap(), MAX_SLEEP);
        assert_eq!(require_schedule(&state, &first.id).unwrap().run_count, 0);
        assert!(state.store.list_rooms().unwrap().is_empty());
        assert!(state.schedule_locks.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn due_task_wakes_hub_if_it_fell_asleep_while_waiting_for_lock() {
        let state = fixture();
        let task = overdue(&state, json!({"kind":"once","run_at_ms":1}));
        let held = lock_schedule(&state, &task.id).await;
        let tick = scheduler_tick(&state);
        tokio::pin!(tick);
        assert!(futures_util::poll!(&mut tick).is_pending());
        state.enter_sleep(true).await.unwrap();
        drop(held);
        tick.await.unwrap();
        assert!(!state.is_sleeping());
        assert_eq!(require_schedule(&state, &task.id).unwrap().run_count, 1);
    }

    #[tokio::test]
    async fn notification_wakes_worker_for_new_due_task_and_history_defaults_to_fifty() {
        let state = fixture();
        state.store.set_paused(true).unwrap();
        let mut events = state.ui_tx.subscribe();
        spawn_scheduler(state.clone());
        tokio::task::yield_now().await;
        let task = create(&state, json!({"trigger":{"kind":"once","run_at_ms":1}}));
        let run = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let WsUiEvent::ScheduleRunRecorded(run) = events.recv().await.unwrap() {
                    break run;
                }
            }
        })
        .await
        .unwrap();
        assert!(!run.manual);
        assert_eq!(run.status, ScheduleRunStatus::SkippedPaused);
        for _ in 0..50 {
            run_schedule_now_op(&state, &task.id).await.unwrap();
        }
        let detail = get_schedule_op(&state, &task.id, None).unwrap();
        let history = list_schedule_runs_op(&state, &task.id, None).unwrap();
        assert_eq!(detail["recent_runs"], history["runs"]);
        assert_eq!(history["runs"].as_array().unwrap().len(), 50);
        assert_eq!(
            list_schedule_runs_op(&state, &task.id, Some(51)).unwrap()["runs"][50]["id"],
            run.id
        );
    }

    #[tokio::test]
    async fn mcp_schedule_all_operations_and_roles() {
        use crate::{
            auth::AuthRole,
            mcp::{FlockMcpServer, build_mcp_session_manager},
        };
        use rmcp::{
            ServerHandler,
            model::{CallToolRequestParams, CallToolResponse, RequestId},
            service::RequestContext,
            transport::streamable_http_server::session::SessionManager,
        };
        let server = FlockMcpServer::new(fixture());
        let (_, transport) = build_mcp_session_manager().create_session().await.unwrap();
        let service = rmcp::service::serve_directly(server.clone(), transport, None);
        let list_context = RequestContext::new(RequestId::Number(2), service.peer().clone());
        let listed =
            serde_json::to_value(server.list_tools(None, list_context).await.unwrap()).unwrap();
        let schedule_tool = listed["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "flock_schedule")
            .expect("flock_schedule must be advertised by tools/list");
        let schema = &schedule_tool["inputSchema"];
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        let modes = schema["properties"]["room_mode"]["anyOf"]
            .as_array()
            .unwrap();
        assert!(modes.iter().any(|mode| mode["type"] == "null"));
        assert!(modes.iter().any(|mode| {
            let mode = mode["$ref"]
                .as_str()
                .and_then(|reference| reference.strip_prefix('#'))
                .and_then(|path| schema.pointer(path))
                .unwrap_or(mode);
            mode["type"] == "string"
                && mode["enum"] == json!(["reuse_bound_room", "new_room_per_run"])
        }));
        let call = async |role, args: Value| -> std::result::Result<Value, rmcp::ErrorData> {
            let mut ctx = RequestContext::new(RequestId::Number(1), service.peer().clone());
            let (mut parts, _) = axum::http::Request::new(()).into_parts();
            parts.extensions.insert(role);
            ctx.extensions.insert(parts);
            let req = CallToolRequestParams::new("flock_schedule")
                .with_arguments(args.as_object().unwrap().clone());
            let CallToolResponse::Complete(res) = server.call_tool(req, ctx).await? else {
                panic!("expected complete schedule response")
            };
            Ok(serde_json::from_str(&res.content[0].as_text().unwrap().text).unwrap())
        };
        let peer = AuthRole::Peer;
        let list = json!({"operation":"list"});
        let err = call(AuthRole::Federation, list.clone()).await.unwrap_err();
        assert_eq!(err.data.unwrap()["code"], "permission_denied");
        let invalid = json!({"operation":"list","unexpected":true});
        assert!(serde_json::from_value::<crate::mcp::FlockScheduleParams>(invalid).is_err());
        let mut args = request();
        args["operation"] = json!("create");
        args["trigger"] = json!({"kind":"cron","expr":"0 9 * * *","timezone":null});
        let denied = call(peer, args.clone()).await.unwrap_err();
        assert_eq!(denied.data.unwrap()["code"], "permission_denied");
        let task = call(AuthRole::Admin, args).await.unwrap();
        let id = &task["id"];
        assert!(id.is_string());
        assert_eq!(
            call(AuthRole::Admin, list.clone()).await.unwrap(),
            json!({"schedules":[task]})
        );
        for invalid in [
            json!({"operation":"update","id":id}),
            json!({"operation":"update","id":id,"room_id":"r","clear_room_id":true}),
            json!({"operation":"runs","id":id,"limit":0}),
            json!({"operation":"get","id":".."}),
        ] {
            assert_eq!(
                call(AuthRole::Admin, invalid).await.unwrap_err().data.unwrap()["code"],
                "invalid_request"
            );
        }
        let updated = call(
            AuthRole::Admin,
            json!({"operation":"update","id":id,"prompt":"Check again","enabled":false}),
        )
        .await
        .unwrap();
        assert_eq!(updated["prompt"], "Check again");
        let result = call(AuthRole::Admin, json!({"operation":"run_now","id":id}))
            .await
            .unwrap();
        assert_eq!(result["schedule"]["enabled"], false);
        assert_eq!(result["run"]["status"], "succeeded");
        assert_eq!(result["run"]["manual"], true);
        assert_eq!(
            call(peer, json!({"operation":"get","id":id}))
                .await
                .unwrap(),
            json!({"schedule":result["schedule"],"recent_runs":[result["run"]]})
        );
        assert_eq!(
            call(peer, json!({"operation":"runs","id":id,"limit":1}))
                .await
                .unwrap(),
            json!({"runs":[result["run"]]})
        );
        assert_eq!(
            call(AuthRole::Admin, json!({"operation":"delete","id":id}))
                .await
                .unwrap(),
            json!({"deleted":true,"id":id})
        );
        assert_eq!(call(peer, list).await.unwrap(), json!({"schedules":[]}));
        assert!(
            server
                .get_info()
                .instructions
                .unwrap()
                .contains("flock_schedule")
        );
    }

    fn overdue(state: &HubState, trigger: Value) -> ScheduledTask {
        let mut req = request();
        req["trigger"] = trigger;
        state
            .store
            .create_schedule(&serde_json::from_value(req).unwrap(), 1)
            .unwrap()
    }

    #[tokio::test]
    async fn concurrent_ticks_consume_one_slot_and_skip_missed_intervals() {
        let state = fixture();
        let once = overdue(&state, json!({"kind":"once","run_at_ms":1}));
        let repeating = overdue(&state, json!({"kind":"interval","every_secs":60}));
        state.enter_sleep(true).await.unwrap();
        let before = now_unix_ms();
        let (first, second) = tokio::join!(scheduler_tick(&state), scheduler_tick(&state));
        assert!(first.unwrap() <= Duration::from_secs(30));
        assert!(second.unwrap() <= Duration::from_secs(30));
        assert!(!state.is_sleeping());
        let once = require_schedule(&state, &once.id).unwrap();
        assert!(!once.enabled && once.next_run_at.is_none());
        let repeating = require_schedule(&state, &repeating.id).unwrap();
        assert!(repeating.enabled && repeating.next_run_at.unwrap() > before);
        assert_eq!(
            repeating.next_run_at,
            Some(repeating.last_run_at.unwrap() + 60_000)
        );
        for task in [once, repeating] {
            assert_eq!(task.run_count, 1);
            let runs = state.store.list_schedule_runs(&task.id, 10).unwrap();
            assert_eq!(runs.len(), 1);
            assert!(!runs[0].manual);
            assert_eq!(runs[0].status, ScheduleRunStatus::Succeeded);
        }
        assert_eq!(state.store.list_deliveries(None, 10).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn paused_skips_are_broadcast_and_only_automatic_runs_consume_slots() {
        let state = fixture();
        state.store.set_paused(true).unwrap();
        let once = overdue(&state, json!({"kind":"once","run_at_ms":1}));
        let repeating = overdue(&state, json!({"kind":"interval","every_secs":60}));
        state.enter_sleep(true).await.unwrap();
        let manual = run_schedule_now_op(&state, &once.id).await.unwrap();
        assert!(!state.is_sleeping());
        assert!(manual.schedule.enabled && manual.run.manual);
        assert_eq!(manual.schedule.next_run_at, once.next_run_at);
        assert_eq!(manual.run.status, ScheduleRunStatus::SkippedPaused);
        let mut events = state.ui_tx.subscribe();
        let before = now_unix_ms();
        scheduler_tick(&state).await.unwrap();
        for id in [&once.id, &repeating.id] {
            let task = require_schedule(&state, id).unwrap();
            assert_eq!(task.run_count, 0);
            assert_eq!(task.last_run_status, Some(ScheduleRunStatus::SkippedPaused));
            assert!(matches!(events.try_recv(), Ok(WsUiEvent::ScheduleUpdated(s)) if s == task));
            let WsUiEvent::ScheduleRunRecorded(run) = events.try_recv().unwrap() else {
                panic!("missing run event")
            };
            assert_eq!(&run.schedule_id, id);
            assert_eq!(run.status, ScheduleRunStatus::SkippedPaused);
            assert!(!run.manual && run.room_id.is_none() && run.message_id.is_none());
            assert_eq!((run.target_count, run.dispatched_count), (1, 0));
            assert!(run.delivery_ids.is_empty());
            assert_eq!(run.error.as_deref(), Some("skipped: hub is paused"));
        }
        let once = require_schedule(&state, &once.id).unwrap();
        assert!(!once.enabled && once.next_run_at.is_none());
        let repeating = require_schedule(&state, &repeating.id).unwrap();
        assert!(repeating.enabled && repeating.next_run_at.unwrap() > before);
        assert!(state.store.list_rooms().unwrap().is_empty());
    }

    #[tokio::test]
    async fn reuse_repairs_missing_and_archived_bindings_and_new_room_never_rebinds() {
        let state = fixture();
        let task = create(&state, json!({"room_id":"missing"}));
        let first = run_schedule_now_op(&state, &task.id).await.unwrap();
        let bound = first.run.room_id.unwrap();
        assert_ne!(bound, "missing");
        assert_eq!(first.schedule.room_id.as_ref(), Some(&bound));
        let second = run_schedule_now_op(&state, &task.id).await.unwrap();
        assert_eq!(second.run.room_id.as_ref(), Some(&bound));
        state.store.update_room(&bound, None, Some(true)).unwrap();
        let repaired = run_schedule_now_op(&state, &task.id).await.unwrap();
        assert_ne!(repaired.run.room_id.as_ref(), Some(&bound));
        assert!(repaired.run.room_id.is_some());
        assert_eq!(repaired.schedule.room_id, repaired.run.room_id);
        assert_eq!(
            require_schedule(&state, &task.id).unwrap().room_id,
            repaired.run.room_id
        );
        let task = create(
            &state,
            json!({
                "room_mode":"new_room_per_run", "room_id":repaired.run.room_id
            }),
        );
        let a = run_schedule_now_op(&state, &task.id).await.unwrap();
        let b = run_schedule_now_op(&state, &task.id).await.unwrap();
        assert_ne!(a.run.room_id, b.run.room_id);
        assert_ne!(a.run.room_id, task.room_id);
        assert_ne!(b.run.room_id, task.room_id);
        assert_eq!(b.schedule.room_id, task.room_id);
    }

    #[tokio::test]
    async fn invalid_targets_do_not_block_valid_peers_or_create_orphan_rooms() {
        let state = fixture();
        let mut denied = state.store.get_peer("grok").unwrap().unwrap();
        denied.permissions.can_be_called = false;
        state.store.upsert_peer(&denied).unwrap();
        let mut cloud = denied.clone();
        cloud.id = "cloud".into();
        cloud.permissions.can_be_called = true;
        cloud.harness_kind = HarnessKind::Cloud;
        cloud.endpoint = PeerEndpoint::CloudPull {
            node_id: None,
            token_id: None,
        };
        state.store.upsert_peer(&cloud).unwrap();
        let mut targets = vec![
            json!({"peer_id":"missing"}),
            json!({"peer_id":"human"}),
            json!({"peer_id":"grok"}),
            json!({"peer_id":"cloud"}),
            json!({"peer_id":"antigravity", "session_strategy":{"kind":"existing","session_id":"bad/id"}}),
        ];
        let task = create(&state, json!({"targets":targets}));
        let failed = run_schedule_now_op(&state, &task.id).await.unwrap().run;
        assert_eq!(failed.status, ScheduleRunStatus::Failed);
        assert_eq!(failed.dispatched_count, 0);
        assert!(failed.room_id.is_none() && failed.message_id.is_none());
        assert!(failed.delivery_ids.is_empty());
        assert!(state.store.list_rooms().unwrap().is_empty());
        for reason in [
            "unknown peer 'missing'",
            "human",
            "can_be_called",
            "cloud",
            "Antigravity",
        ] {
            assert!(failed.error.as_deref().unwrap().contains(reason));
        }
        targets.extend([json!({"peer_id":"dsh"}), json!({"peer_id":"chatgpt"})]);
        let task = create(&state, json!({"targets":targets}));
        let run = run_schedule_now_op(&state, &task.id).await.unwrap().run;
        assert_eq!(run.status, ScheduleRunStatus::Partial);
        assert_eq!(run.target_count, targets.len());
        assert_eq!(run.dispatched_count, 2);
        assert_eq!(run.delivery_ids.len(), 2);
        let room_id = run.room_id.unwrap();
        assert_eq!(
            state.store.list_room_messages(&room_id, 10).unwrap().len(),
            1
        );
        state
            .store
            .set_room_cloud_opt_in_peers(&room_id, &[cloud.id])
            .unwrap();
        let task = create(
            &state,
            json!({"room_id":room_id,"targets":[{"peer_id":"cloud"}]}),
        );
        let run = run_schedule_now_op(&state, &task.id).await.unwrap().run;
        assert_eq!(run.status, ScheduleRunStatus::Succeeded);
        assert_eq!(run.room_id.as_ref(), Some(&room_id));
    }

    #[tokio::test]
    async fn collapsed_duplicate_route_counts_as_partial() {
        let state = fixture();
        let task = create(
            &state,
            json!({"targets":[{"peer_id":"chatgpt"},{"peer_id":"codex"}]}),
        );
        let run = run_schedule_now_op(&state, &task.id).await.unwrap().run;
        assert_eq!(run.status, ScheduleRunStatus::Partial);
        assert_eq!((run.dispatched_count, run.target_count), (1, 2));
        assert_eq!(
            run.error.as_deref(),
            Some("dispatched 1 of 2 targets (duplicate route collapsed by queue)")
        );
    }

    fn create(state: &HubState, fields: Value) -> ScheduledTask {
        let mut req = request();
        req.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        create_schedule_op(state, &serde_json::from_value(req).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn new_session_uses_only_a_nonblank_default_workspace() {
        let state = fixture();
        let target = json!({"peer_id":"dsh","session_strategy":{"kind":"new","cwd":"  "}});
        for (default_cwd, expected) in [("  ", None), ("  /tmp/check  ", Some("/tmp/check"))] {
            let route = prepare_target(
                &state,
                serde_json::from_value(target.clone()).unwrap(),
                None,
                Some(default_cwd),
            )
            .unwrap();
            let SessionStrategy::New { cwd, .. } = route.session_strategy else {
                panic!("expected a new session")
            };
            assert_eq!(cwd.as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn distinct_sessions_and_peers_share_one_message_in_target_order() {
        let state = fixture();
        let task = create(
            &state,
            json!({
                "targets":[
                    {"peer_id":"@codex", "session_strategy":{"kind":"existing", "session_id":"one"}},
                    {"peer_id":"dsh", "session_strategy":{"kind":"new", "cwd":"  "}},
                    {"peer_id":"chatgpt", "session_strategy":{"kind":"existing", "session_id":"two"}}
                ], "default_cwd":"/tmp/check"
            }),
        );
        let ScheduleRun { schedule, run } = run_schedule_now_op(&state, &task.id).await.unwrap();
        assert!(run.manual);
        assert_eq!(schedule.next_run_at, task.next_run_at);
        assert!(schedule.enabled);
        assert_eq!(run.status, ScheduleRunStatus::Succeeded);
        assert_eq!(run.target_count, task.targets.len());
        assert_eq!(run.dispatched_count, run.target_count);
        assert_eq!(
            state.store.list_deliveries(None, 10).unwrap().len(),
            task.targets.len()
        );
        let deliveries: Vec<_> = run
            .delivery_ids
            .iter()
            .map(|id| state.store.get_delivery(id).unwrap().unwrap())
            .collect();
        assert_eq!(deliveries.len(), task.targets.len());
        assert!(
            deliveries
                .iter()
                .all(|d| Some(&d.message_id) == run.message_id.as_ref())
        );
        assert_eq!(deliveries[0].target_peer, "chatgpt");
        assert_eq!(deliveries[0].target_session.as_deref(), Some("one"));
        assert_eq!(deliveries[1].target_peer, "dsh");
        assert_eq!(json!(deliveries[1].session_strategy)["cwd"], "/tmp/check");
        assert_eq!(deliveries[2].target_peer, "chatgpt");
        assert_eq!(deliveries[2].target_session.as_deref(), Some("two"));
        let room = state
            .store
            .get_room(run.room_id.as_ref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(room.members.len(), 2);
        let messages = state.store.list_room_messages(&room.id, 10).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].from_peer, "human");
        assert_eq!(messages[0].content, task.prompt);
    }

    #[tokio::test]
    async fn http_manual_run_on_disabled_schedule_preserves_slot_and_records_delivery() {
        let state = fixture();
        let url = serve(state.clone()).await;
        let client = reqwest::Client::new();
        let mut req = request();
        req["enabled"] = json!(false);
        req["default_cwd"] = json!("/tmp/check");
        let task: Value = client
            .post(&url)
            .json(&req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let item = format!("{url}/{}", task["id"].as_str().unwrap());
        let response = client.post(format!("{item}/run")).send().await.unwrap();
        assert_eq!(response.status(), 200);
        let result: Value = response.json().await.unwrap();
        let run = &result["run"];
        assert_eq!(run["manual"], true);
        assert_eq!(run["status"], "succeeded");
        assert_eq!(run["dispatched_count"], 1);
        assert_eq!(result["schedule"]["enabled"], false);
        assert!(result["schedule"]["next_run_at"].is_null());
        let deliveries = state.store.list_deliveries(None, 10).unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(run["delivery_ids"], json!([deliveries[0].id]));
        assert_eq!(json!(deliveries[0].session_strategy)["cwd"], "/tmp/check");
        let detail: Value = client
            .get(&item)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(detail["recent_runs"], json!([run]));
        assert_eq!(detail["schedule"], result["schedule"]);
        let history: Value = client
            .get(format!("{item}/runs?limit=1"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(history, json!({"runs":[run]}));
    }

    #[tokio::test]
    async fn http_admin_crud_and_peer_permissions() {
        let state = fixture();
        let url = serve(state.clone()).await;
        let client = reqwest::Client::new();
        let created = client.post(&url).json(&request()).send().await.unwrap();
        assert_eq!(created.status(), 200);
        let task: Value = created.json().await.unwrap();
        let id = task["id"].as_str().unwrap();
        let item = format!("{url}/{id}");
        let runs = format!("{item}/runs");
        let patch = json!({"enabled":false, "name":"Updated"});
        for write in [
            client.post(&url).json(&request()),
            client.patch(&item).json(&patch),
            client.delete(&item),
            client.post(format!("{item}/run")),
        ] {
            assert_eq!(
                write
                    .header("x-flock-peer", "dsh")
                    .send()
                    .await
                    .unwrap()
                    .status(),
                403
            );
        }
        for read in [&url, &item, &runs] {
            for get in [
                client.get(read),
                client.get(read).header("x-flock-peer", "dsh"),
            ] {
                assert_eq!(get.send().await.unwrap().status(), 200);
            }
        }
        for body in [
            json!({}),
            json!({"room_id":"room", "clear_room_id":true}),
            json!({"clear_default_cwd":true, "default_cwd":"/tmp"}),
        ] {
            assert_eq!(
                client
                    .patch(&item)
                    .json(&body)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                400
            );
        }
        for invalid in ["%20", "%2F", "%5C", "bad%0A", "%20..%20", "%20.%20"] {
            assert_eq!(
                client
                    .get(format!("{url}/{invalid}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                400
            );
        }
        for limit in ["0", "-1", "bad"] {
            assert_eq!(
                client
                    .get(format!("{runs}?limit={limit}"))
                    .send()
                    .await
                    .unwrap()
                    .status(),
                400
            );
        }
        let updated = client.patch(&item).json(&patch).send().await.unwrap();
        assert_eq!(updated.status(), 200);
        let updated: Value = updated.json().await.unwrap();
        assert_eq!(updated["enabled"], false);
        assert_eq!(updated["name"], "Updated");
        let mut events = state.ui_tx.subscribe();
        let deleted = client.delete(&item).send().await.unwrap();
        assert_eq!(deleted.status(), 200);
        assert_eq!(
            deleted.json::<Value>().await.unwrap(),
            json!({"deleted":true, "id":id})
        );
        assert!(matches!(events.try_recv(), Ok(WsUiEvent::ScheduleDeleted(s)) if s.id == id));
        for missing in [
            client.get(&item),
            client.get(&runs),
            client.patch(&item).json(&patch),
            client.delete(&item),
            client.post(format!("{item}/run")),
        ] {
            assert_eq!(missing.send().await.unwrap().status(), 404);
        }
        assert!(state.schedule_locks.lock().unwrap().is_empty());
    }

    fn request() -> Value {
        json!({
            "name":"Daily check", "prompt":"Report progress",
            "trigger":{"kind":"interval","every_secs":60},
            "targets":[{"peer_id":"dsh","session_strategy":{"kind":"new"}}]
        })
    }

    async fn serve(state: Arc<HubState>) -> String {
        let addr = crate::state::sessiongraph_tests::serve(crate::build_router(state)).await;
        format!("http://{addr}/api/v1/schedules")
    }

    #[tokio::test]
    async fn http_create_broadcasts_and_lists_for_peer() {
        let state = fixture();
        let mut events = state.ui_tx.subscribe();
        let url = serve(state.clone()).await;
        let client = reqwest::Client::new();
        let created = client.post(&url).json(&request()).send().await.unwrap();
        assert_eq!(created.status(), 200);
        let task: Value = created.json().await.unwrap();
        assert!(task["enabled"].as_bool().unwrap());
        assert!(
            matches!(events.try_recv(), Ok(WsUiEvent::ScheduleUpdated(s)) if s.id == task["id"])
        );
        let list = client
            .get(&url)
            .header("x-flock-peer", "dsh")
            .send()
            .await
            .unwrap();
        assert_eq!(list.status(), 200);
        assert_eq!(
            list.json::<Value>().await.unwrap(),
            json!({"schedules":[task]})
        );
    }

    #[tokio::test]
    async fn scheduler_uses_earliest_future_slot_before_thirty_second_cap() {
        let state = fixture();
        let now = now_unix_ms();
        let mut req = request();
        req["trigger"] = json!({"kind":"interval","every_secs":10});
        state
            .store
            .create_schedule(&serde_json::from_value(req).unwrap(), now)
            .unwrap();
        let delay = scheduler_tick(&state).await.unwrap();
        assert!(delay >= Duration::from_secs(5));
        assert!(delay < Duration::from_secs(20));
    }
}
