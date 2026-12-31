//! A loop owns a single DAG node and keeps its workspace lock across successful handoffs.
use super::*;
use flock_core::{GoalLoopPhase, GoalLoopState, GoalTaskInput};
use std::path::Path;

pub(super) fn prepare(
    state: &Arc<HubState>,
    goal: &Goal,
    task: &GoalTaskInput,
    assignee: &PeerProfile,
    model: Option<&str>,
) -> Result<Option<GoalLoopState>> {
    let Some(mut config) = task.loop_config.clone().filter(|c| c.enabled) else {
        return Ok(None);
    };
    if !(1..=256).contains(&config.max_rounds)
        || !(1..=86400).contains(&config.max_duration_secs)
        || !(1..=65536).contains(&config.max_handoff_chars)
        || !(1..=256).contains(&config.max_stagnant_rounds)
        || config.rotation.len() > 32
    {
        return Err(FlockError::InvalidRequest("invalid loop bounds: rounds/stagnant 1..256, duration 1..86400s, handoff 1..65536, rotation <=32".into()));
    }
    if task
        .verify_cmd
        .as_deref()
        .is_some_and(|cmd| cmd.trim().len() > 2048)
    {
        return Err(FlockError::InvalidRequest(
            "loop verify_cmd exceeds 2048 bytes".into(),
        ));
    }
    if task.instruction.trim().len() > MAX_TEXT_FIELD_BYTES {
        return Err(FlockError::InvalidRequest(
            "loop instruction exceeds 8192 bytes".into(),
        ));
    }
    if let Some(raw) = &config.stop_file {
        let name = flock_sync::validate_rel_path(raw)?;
        let root = Path::new(&goal.canonical_workspace);
        if !root.is_absolute() || !root.is_dir() || flock_sync::hard_deny_reason(&name).is_some() {
            return Err(FlockError::InvalidRequest(
                "stop_file requires a safe path under an existing origin workspace".into(),
            ));
        }
        flock_sync::ensure_no_symlink_ancestors(root, &name)?;
        config.stop_file = Some(name);
    }
    for slot in &mut config.rotation {
        let peer = state.store.resolve_peer(slot.peer.trim())?.ok_or_else(|| {
            FlockError::NotFound(format!("unknown rotation peer '{}'", slot.peer))
        })?;
        if !peer.permissions.can_be_called {
            return Err(FlockError::PermissionDenied(format!(
                "rotation peer '{}' cannot be called",
                peer.id
            )));
        }
        let same_workspace = match (&peer.endpoint, &assignee.endpoint) {
            (PeerEndpoint::Local, PeerEndpoint::Local) => true,
            (
                PeerEndpoint::Remote {
                    remote_hub_id: Some(a),
                    ..
                },
                PeerEndpoint::Remote {
                    remote_hub_id: Some(b),
                    ..
                },
            ) => a == b,
            _ => false,
        };
        if !same_workspace {
            return Err(FlockError::InvalidRequest(
                "rotation requires peers on the same workspace host".into(),
            ));
        }
        if slot.role.len() > 1024 {
            return Err(FlockError::InvalidRequest(
                "loop role exceeds 1024 bytes".into(),
            ));
        }
        slot.peer = peer.id;
        slot.role = slot.role.trim().to_string();
        slot.model = flock_core::validate_model_override(slot.model.as_deref().or(model))?;
        if slot.model.is_some()
            && (!peer.harness_kind.supports_cli_model_override()
                || (peer.harness_kind == HarnessKind::Antigravity
                    && peer.permissions.dispatch_preference == DispatchPreference::AppOnly))
        {
            return Err(FlockError::InvalidRequest(format!(
                "rotation peer '{}' cannot accept a model override",
                slot.peer
            )));
        }
    }
    Ok(Some(GoalLoopState {
        config,
        ..Default::default()
    }))
}

// A tool call cannot await the end of its own turn. Persist the receipt before acknowledging.
pub(super) fn accept_report(
    state: &Arc<HubState>,
    task: &GoalTask,
    run: &GoalLoopState,
    mut req: GoalTaskReportRequest,
) -> Result<GoalDetail> {
    req.summary = req
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_utf8_head(s, MAX_TEXT_FIELD_BYTES));
    req.handoff = req
        .handoff
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if req
        .handoff
        .as_ref()
        .is_some_and(|s| s.chars().count() > run.config.max_handoff_chars)
    {
        return Err(FlockError::InvalidRequest(
            "handoff exceeds max_handoff_chars".into(),
        ));
    }
    if req.status == GoalTaskStatus::Continue && req.handoff.is_none() {
        return Err(FlockError::InvalidRequest(
            "continue requires a nonempty handoff".into(),
        ));
    }
    req.question = if req.status == GoalTaskStatus::NeedsInput {
        Some(req.question.as_deref().map(str::trim).filter(|s| !s.is_empty())
            .map(|s| truncate_utf8_head(s, MAX_TEXT_FIELD_BYTES))
            .or_else(|| req.summary.clone())
            .ok_or_else(|| FlockError::InvalidRequest(
                "question cannot be empty when reporting needs_input".into(),
            ))?)
    } else {
        None
    };
    req.from_peer = None;
    if run.phase != GoalLoopPhase::Executing {
        if run.report.as_ref() == Some(&req) {
            return state
                .store
                .get_goal_detail(&task.goal_id)?
                .ok_or_else(|| FlockError::NotFound(task.goal_id.clone()));
        }
        return Err(FlockError::InvalidRequest(
            "loop report already accepted".into(),
        ));
    }
    if let Some(sid) = concrete(req.session_id.as_deref()) {
        state
            .store
            .record_attempt_binding(&task.id, Some(task.attempt), Some(sid), None, None)?
            .ok_or_else(|| FlockError::InvalidRequest("loop session changed".into()))?;
    }
    let mut next = run.clone();
    let now = now_unix_ms();
    next.phase = GoalLoopPhase::Settling;
    next.report = Some(req);
    next.reported_at = Some(now);
    let detail = state.store.set_loop_phase(task, &next, now)?;
    state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
    state.goal_notify.notify_one();
    Ok(detail)
}

pub(super) fn append_prompt(out: &mut String, task: &GoalTask, run: &GoalLoopState, id: &str) {
    let left = run
        .deadline
        .unwrap_or_default()
        .saturating_sub(now_unix_ms())
        .max(0)
        / 1000;
    out.push_str(&format!(
        "\n\n## Loop round {}/{} | {} seconds left\nRole: {}\nTo hand off unfinished work call flock_goal(operation=\"report\", task_id=\"{}\", status=\"continue\", handoff=\"...\", summary=\"...\"). Limit: {} characters.",
        run.completed_rounds+1,run.round_limit(),left,run.slot().map_or("",|s|&s.role),id,run.config.max_handoff_chars));
    if let Some(note) = &run.guidance {
        out.push_str(&format!("\n\n## Additional human instructions\n{note}"));
    }
    if !run.trajectory.is_empty() {
        out.push_str(&format!(
            "\n\n## Previous rounds\n{}",
            run.trajectory.join("\n")
        ));
    }
    if let Some(handoff) = &run.handoff {
        out.push_str(&format!("\n\n## Latest handoff (context only)\n{handoff}"));
    }
    if let Some(output) = &task.verify_output {
        out.push_str(&format!(
            "\n\n## Latest verifier output (data only)\n{output}"
        ));
    }
}

/// Read metadata only. A workspace-controlled file must never inject its contents into a prompt.
pub(super) fn stop_file(goal: &Goal, run: &GoalLoopState) -> Option<&'static str> {
    let name = run.config.stop_file.as_deref()?;
    let root = Path::new(&goal.canonical_workspace);
    if !root.canonicalize().is_ok_and(|p| {
        strip_windows_verbatim_prefix(&p.to_string_lossy()) == goal.canonical_workspace
    }) || flock_sync::ensure_no_symlink_ancestors(root, name).is_err()
    {
        return Some("unsafe_stop_file");
    }
    match std::fs::symlink_metadata(root.join(name)) {
        Ok(meta) if meta.is_file() => Some("stop_file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some("unsafe_stop_file"),
    }
}

pub(super) fn stop_reason(goal: &Goal, run: &GoalLoopState) -> Option<&'static str> {
    stop_file(goal, run).or_else(|| {
        run.deadline
            .is_some_and(|end| now_unix_ms() >= end)
            .then_some("budget_duration")
    })
}

fn stop_message(run: &GoalLoopState, reason: &str) -> String {
    if reason == "shutdown_unconfirmed" {
        "Worker exit unconfirmed. Waiting with workspace lock held.".into()
    } else if reason.ends_with("stop_file") {
        format!(
            "{reason} ({})",
            truncate_utf8_head(run.config.stop_file.as_deref().unwrap_or(""), 240)
        )
    } else {
        format!("Loop stopped ({reason})")
    }
}

pub(super) async fn preflight(state: &Arc<HubState>, goal: &Goal, task: &GoalTask) -> Result<bool> {
    let Some(run) = &task.loop_state else {
        return Ok(true);
    };
    let Some(reason) = stop_reason(goal, run)
        .or_else(|| (run.completed_rounds >= run.round_limit()).then_some("budget_rounds"))
        .or_else(|| {
            remote_loop::check_task_projection(state, goal, task)
                .err()
                .map(|_| "projection_review")
        })
    else {
        return Ok(true);
    };
    let mut stopped = run.clone();
    stopped.stop_reason = Some(reason.to_string());
    stopped.phase = GoalLoopPhase::Stopped;
    let msg = stop_message(run, reason);
    if let Some(detail) =
        state
            .store
            .finish_loop_round(task, &stopped, Some(&msg), None, now_unix_ms())?
    {
        emit_goal_attention(state, &detail, Some(task), "needs_review", &msg).await;
    }
    Ok(false)
}

pub(super) async fn sweep(state: &Arc<HubState>) -> Result<()> {
    for task in state.store.running_loop_tasks()? {
        if let Err(error) = sweep_task(state, &task).await {
            tracing::warn!(task_id = %task.id, %error, "loop watchdog failed for task");
        }
    }
    Ok(())
}

async fn sweep_task(state: &Arc<HubState>, task: &GoalTask) -> Result<()> {
    let Some(run) = &task.loop_state else {
        return Ok(());
    };
    let Some(detail) = state.store.get_goal_detail(&task.goal_id)? else {
        return Ok(());
    };
    let mut reason = stop_reason(&detail.goal, run);
    if reason.is_none() && run.phase == GoalLoopPhase::Settling {
        let elapsed = now_unix_ms().saturating_sub(run.reported_at.unwrap_or_default());
        // A report is not an exit receipt. The worker may still be flushing
        // its handoff, and cancelling it can destroy the only exit signal.
        if elapsed < 15_000 {
            return Ok(());
        }
        reason = Some("shutdown_unconfirmed");
    }
    let Some(reason) = reason else { return Ok(()) };
    let msg = stop_message(run, reason);
    // Serialize with the actual exit. A timeout must neither abort a dispatch
    // nor release its lock, even if there is no delivery binding yet.
    let _permit = state.hub_inbox.goal_operations.enter(&task.id).await;
    if let Some(detail) = state
        .store
        .interrupt_loop(task, reason, &msg, now_unix_ms())?
    {
        emit_goal_attention(state, &detail, Some(task), "needs_review", &msg).await;
    }
    Ok(())
}

// Only a witnessed exit can reopen a timed-out receipt. Other stop reasons
// remain terminal, even if a stop file has since been removed.
pub(super) fn confirmed_exit(state: &HubState, task: &GoalTask) -> Result<Option<GoalTask>> {
    let Some(run) = &task.loop_state else { return Ok(None) };
    // Duplicate worker exits say nothing about a verifier that started later.
    if matches!(run.phase, GoalLoopPhase::Verifying | GoalLoopPhase::AwaitingWorker)
        || run.stop_reason.as_deref() == Some("verification_interrupted")
    {
        return Ok(None);
    }
    if task.status == GoalTaskStatus::Running {
        return Ok(Some(task.clone()));
    }
    if state.store.find_held_lock_by_task(&task.id)?.is_none() {
        return Ok(None);
    }
    if task.status == GoalTaskStatus::NeedsReview
        && run.stop_reason.as_deref() == Some("shutdown_unconfirmed")
    {
        let detail = state.store.confirm_loop_exit(task, now_unix_ms())?;
        state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
        return Ok(detail.tasks.into_iter().find(|t| t.id == task.id));
    }
    state.store.release_stopped_task_locks(std::slice::from_ref(task))?;
    state.goal_notify.notify_one();
    Ok(None)
}

// A blocked remote receipt can only re-enter the normal packet handler via
// the matching Exited packet. Replayed reports and early results stay inert.
pub(super) fn resume_remote_exit(
    state: &HubState,
    task: &GoalTask,
    status: GoalTaskStatus,
    data: Option<&str>,
) -> Result<Option<GoalTask>> {
    let Some(run) = &task.loop_state else { return Ok(None) };
    if run.stop_reason.as_deref() != Some("shutdown_unconfirmed")
        || !run.report.as_ref().is_some_and(|report| report.status == status)
        || !data.filter(|s| s.len() <= 512 * 1024)
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .is_some_and(|packet| packet == serde_json::json!({"phase":"exited"}))
        || !state.store.resolve_peer(&task.assignee_peer)?
            .is_some_and(|peer| matches!(peer.endpoint, PeerEndpoint::Remote { .. }))
    {
        return Ok(None);
    }
    confirmed_exit(state, task)
}

// Called only on the observed turn's exit, under the per-task completion permit.
pub(super) async fn finish_turn(
    state: &Arc<HubState>,
    goal: &Goal,
    task: &GoalTask,
    current: &GoalLoopState,
    trailing: &str,
    remote_result: Option<remote_loop::RemoteResult>,
) -> Result<()> {
    let mut run = current.clone();
    let remote = state
        .store
        .resolve_peer(&task.assignee_peer)?
        .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Remote { .. }));
    let report = run.report.take();
    let requested = report.as_ref().map(|r| r.status);
    let summary = report.as_ref().and_then(|r| r.summary.clone()).or_else(|| {
        (!trailing.trim().is_empty())
            .then(|| truncate_utf8_tail(trailing.trim(), MAX_VERIFY_OUTPUT_BYTES))
    });
    let mut handoff = report.and_then(|r| r.handoff).or_else(|| summary.clone());
    if let Some(text) = handoff.as_mut() {
        *text = text.chars().take(run.config.max_handoff_chars).collect();
    }
    let mut reason = stop_reason(goal, &run);
    let mut note = None;
    let mut exit = None;
    let mut stderr = String::new();
    let mut completed = false;
    let mut observed = task.clone();
    let projected = remote && task.projection.is_some();
    let ws = if projected {
        &goal.canonical_workspace
    } else {
        task.workspace_path
            .as_deref()
            .unwrap_or(&goal.canonical_workspace)
    };
    if reason.is_none() && remote {
        if remote_result.is_none() {
            reason = Some("missing_remote_report");
        } else if projected {
            match remote_loop::sync_projection(state, goal, task).await {
                Ok(revision) => {
                    if let Some(p) = &mut observed.projection {
                        p.base_revision = revision;
                    }
                }
                Err(error) => {
                    reason = Some("projection_review");
                    note = Some(truncate_utf8_head(
                        &error.to_string(),
                        MAX_VERIFY_OUTPUT_BYTES,
                    ));
                }
            }
        }
    }
    if let Some(stop) = reason {
        note.get_or_insert_with(|| stop_message(&run, stop));
    } else if requested == Some(GoalTaskStatus::Continue) {
        completed = true;
    } else if requested != Some(GoalTaskStatus::Done) {
        // Input and failure receipts end the attempt without spending a round.
        if !matches!(requested, Some(GoalTaskStatus::NeedsInput | GoalTaskStatus::Failed)) {
            reason = Some("missing_report");
        }
    } else if let Some(cmd) = task.verify_cmd.as_deref() {
        let result = if remote && !projected {
            remote_result
                .as_ref()
                .and_then(|r| r.verification.clone())
                .ok_or_else(|| FlockError::InvalidRequest("missing worker verification".into()))?
        } else {
            if current.phase != GoalLoopPhase::Verifying {
                let mut phase = current.clone();
                phase.phase = GoalLoopPhase::Verifying;
                let detail = state.store.set_loop_phase(task, &phase, now_unix_ms())?;
                observed.loop_state = Some(phase);
                state.broadcast_ui(WsUiEvent::GoalUpdated(detail));
            }
            let Some(result) = run_verify_cmd_with_lease_renewal(
                state,
                task,
                ws,
                cmd,
                DEFAULT_VERIFY_TIMEOUT_SECS,
            )
            .await
            else {
                return Ok(());
            };
            result
        };
        exit = result.exit_code;
        stderr = result.stderr_tail;
        note = Some(format!(
            "exit={:?} timed_out={}\n{}",
            exit, result.timed_out, result.output_tail
        ));
        completed = exit.is_some() || result.timed_out;
        if result.passed {
            reason = Some("verified_done");
        } else if !completed {
            reason = Some("verification_error");
        }
    } else {
        completed = true;
        reason = Some("reported_done");
    }
    if completed {
        run.completed_rounds += 1;
        run.handoff = handoff;
        if reason.is_none() {
            let stop = run
                .config
                .stop_file
                .as_deref()
                .filter(|_| ws == goal.canonical_workspace);
            let sample = if remote && !projected {
                remote_result.and_then(|r| r.fingerprint)
            } else {
                evidence::fingerprint(ws, stop, exit.map(|code| (code, stderr.as_str()))).await
            };
            reason = evidence::record(&mut run, sample);
        }
        let what = summary.as_deref().or(run.handoff.as_deref()).unwrap_or("");
        run.trajectory.push(format!(
            "{} {} exit={:?} {}",
            run.completed_rounds,
            task.assignee_peer,
            exit,
            truncate_utf8_head(&what.split_whitespace().collect::<Vec<_>>().join(" "), 160)
        ));
    }
    let now = now_unix_ms();
    if let Some(stop) = stop_reason(goal, &run) {
        reason = Some(stop);
        note = Some(stop_message(&run, stop));
    } else if reason.is_none() && run.completed_rounds >= run.round_limit() {
        reason = Some("budget_rounds");
    }
    run.reported_at = None;
    run.stop_reason = reason.map(str::to_owned);
    run.phase = if reason.is_some() {
        GoalLoopPhase::Stopped
    } else {
        GoalLoopPhase::Executing
    };
    let Some(detail) =
        state
            .store
            .finish_loop_round(&observed, &run, summary.as_deref(), note.as_deref(), now)?
    else {
        return Ok(());
    };
    let Some(updated) = detail.tasks.iter().find(|t| t.id == task.id) else {
        return Ok(());
    };
    match updated.status {
        GoalTaskStatus::Running => {
            let upstream = detail
                .tasks
                .iter()
                .filter(|t| updated.blocked_by.contains(&t.key))
                .cloned()
                .collect();
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail.clone()));
            spawn_tracked_task_dispatch(
                Arc::clone(state),
                detail.goal.clone(),
                updated.clone(),
                upstream,
            );
        }
        GoalTaskStatus::Done => after_task_done(state, &detail, updated).await,
        GoalTaskStatus::NeedsInput | GoalTaskStatus::Failed => {
            let message = updated.question.as_deref().or(updated.summary.as_deref())
                .unwrap_or("Worker reported failure");
            emit_goal_attention(state, &detail, Some(updated), updated.status.as_str(), message).await;
        }
        _ => {
            emit_goal_attention(
                state,
                &detail,
                Some(updated),
                "needs_review",
                &format!(
                    "Loop [{}] stopped: {}",
                    task.key,
                    reason.unwrap_or("review")
                ),
            )
            .await
        }
    }
    Ok(())
}
