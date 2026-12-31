//! Scoped loop callbacks travel in the existing GoalTaskReport verification field.
//! Only a matching remote dispatch handle may submit these packets.
use super::*;
use flock_core::{FederationInboundTask, FederationPushEvent, GoalLoopPhase, GoalLoopState};
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum Packet {
    Reported {
        report: GoalTaskReportRequest,
    },
    Exited,
    Finished {
        verification: Option<VerifyOutcome>,
        fingerprint: Option<String>,
    },
}

pub(super) struct RemoteResult {
    pub verification: Option<VerifyOutcome>,
    pub fingerprint: Option<String>,
}

pub(crate) fn is_loop(id: &str) -> bool {
    id.split_once("-attempt-")
        .and_then(|(_, s)| s.strip_suffix("-loop"))
        .is_some_and(|n| n.parse::<u32>().is_ok())
}

pub(super) fn check_projection(
    state: &HubState,
    workspace: &str,
    assignee: &PeerProfile,
    projection: &flock_core::ProjectionRef,
) -> Result<()> {
    let rec = state
        .store
        .get_workspace_projection(&projection.projection_id)?
        .ok_or_else(|| FlockError::NotFound("unknown origin projection".into()))?;
    let PeerEndpoint::Remote {
        remote_hub_id: Some(hub),
        ..
    } = &assignee.endpoint
    else {
        return Err(FlockError::InvalidRequest(
            "a projected loop requires a remote worker".into(),
        ));
    };
    let root = rec
        .origin_workspace
        .as_deref()
        .and_then(|p| std::fs::canonicalize(p).ok())
        .map(|p| strip_windows_verbatim_prefix(&p.to_string_lossy()));
    if rec.role != flock_core::ProjectionRole::Origin
        || rec.peer_hub_id.as_ref() != Some(hub)
        || rec.head_revision.as_ref() != Some(&projection.base_revision)
        || rec.base_revision != rec.head_revision
        || !matches!(
            rec.status,
            flock_core::ProjectionStatus::Ready | flock_core::ProjectionStatus::Applied
        )
        || root.as_deref() != Some(workspace)
    {
        return Err(FlockError::InvalidRequest("loop projection must be resolved and match origin workspace, worker hub and base revision".into()));
    }
    Ok(())
}

pub(super) fn check_task_projection(state: &HubState, goal: &Goal, task: &GoalTask) -> Result<()> {
    if let Some(projection) = &task.projection {
        let peer = state
            .store
            .resolve_peer(&task.assignee_peer)?
            .ok_or_else(|| FlockError::NotFound(task.assignee_peer.clone()))?;
        check_projection(state, &goal.canonical_workspace, &peer, projection)?;
    }
    Ok(())
}

async fn send(
    state: &Arc<HubState>,
    inbound: &FederationInboundTask,
    status: GoalTaskStatus,
    sid: Option<&str>,
    packet: Packet,
) -> Result<()> {
    state
        .federation
        .push_event_to_node(
            state,
            &inbound.origin_node_id,
            inbound.origin_callback_url.as_deref(),
            inbound.origin_callback_token.as_deref(),
            FederationPushEvent::GoalTaskReport {
                task_id: inbound.task_id.clone(),
                status,
                summary: None,
                question: None,
                verify_output: Some(serde_json::to_string(&packet)?),
                session_id: sid.map(str::to_owned),
                from_peer: Some(inbound.remote_peer_id.clone()),
            },
        )
        .await?;
    Ok(())
}

pub(crate) async fn report(
    state: &Arc<HubState>,
    inbound: &FederationInboundTask,
    req: GoalTaskReportRequest,
) -> Result<()> {
    let _permit = state
        .hub_inbox
        .goal_operations
        .enter(&inbound.task_id)
        .await;
    let sid = concrete(req.session_id.as_deref())
        .or_else(|| concrete(inbound.worker_session_id.as_deref()));
    if matches!((concrete(inbound.worker_session_id.as_deref()),sid),(Some(a),Some(b)) if a!=b) {
        return Err(FlockError::InvalidRequest("stale inbound session".into()));
    }
    send(
        state,
        inbound,
        req.status,
        sid,
        Packet::Reported {
            report: req.clone(),
        },
    )
    .await?;
    state
        .store
        .save_inbound_loop_report(&inbound.task_id, inbound.created_at, &req)?;
    if let Some(sid) = sid {
        state
            .store
            .update_federation_inbound_task_session(&inbound.task_id, sid)?;
    }
    Ok(())
}

// These are the terminal errors sent instead of a final loop result.
// Keep their wire values stable. Generic turn notifications may be replayed.
const WORKSPACE_UNAVAILABLE: &str = "worker workspace unavailable";
const VERIFY_DISABLED: &str = "remote verification disabled";
const PROJECTION_UNAVAILABLE: &str = "worker projection unavailable";
const EXIT_DELIVERY_FAILED: &str = "worker exit delivery failed";

pub(super) fn is_terminal_failure(error: &str) -> bool {
    matches!(
        error,
        WORKSPACE_UNAVAILABLE | VERIFY_DISABLED | PROJECTION_UNAVAILABLE | EXIT_DELIVERY_FAILED
    )
}

// No candidate can be promoted on these paths. Release the local writer even
// if the origin is offline. A turn failure is valid after a report was accepted.
async fn finish_without_candidate(
    state: &Arc<HubState>,
    inbound: &FederationInboundTask,
    sid: Option<&str>,
    error: Option<&str>,
) -> Result<()> {
    state
        .store
        .release_projection_locks_by_holder(&inbound.task_id)?;
    state
        .federation
        .push_event_to_node(
            state,
            &inbound.origin_node_id,
            inbound.origin_callback_url.as_deref(),
            inbound.origin_callback_token.as_deref(),
            FederationPushEvent::GoalTaskTurnFinished {
                task_id: inbound.task_id.clone(),
                session_id: sid.map(str::to_owned),
                output_text: None,
                error_text: error.map(str::to_owned),
            },
        )
        .await
}

// Called by the CLI exit / debounced GUI completion path, never by the reporting tool.
pub(crate) async fn finish(
    state: &Arc<HubState>,
    inbound: &FederationInboundTask,
    sid: Option<&str>,
) -> Result<()> {
    let _permit = state
        .hub_inbox
        .goal_operations
        .enter(&inbound.task_id)
        .await;
    // GUI completion notifications can be duplicated. Recheck after the permit.
    if !state
        .store
        .get_federation_inbound_task(&inbound.task_id)?
        .is_some_and(|row| row.created_at == inbound.created_at && !row.awaiting_input)
    {
        return Ok(());
    }
    let Some(req) = state
        .store
        .inbound_loop_report(&inbound.task_id, inbound.created_at)?
    else {
        return finish_without_candidate(state, inbound, sid, None).await;
    };
    let Some(ws) = inbound.workspace_path.as_deref().filter(|p| std::path::Path::new(p).is_dir())
    else {
        return finish_without_candidate(state, inbound, sid, Some(WORKSPACE_UNAVAILABLE))
            .await;
    };
    let verify = inbound.verify_cmd.as_deref().filter(|_| req.status == GoalTaskStatus::Done);
    if verify.is_some() && !state.federation.config_snapshot().await.allow_remote_verify_cmd {
        return finish_without_candidate(state, inbound, sid, Some(VERIFY_DISABLED))
            .await;
    }

    // Only enter the ACK window once we can produce a candidate. A lost reply
    // to Finished may mean the origin is already pulling it, so retain that lock.
    if let Err(error) = state
        .store
        .hold_loop_projection_for_ack(&inbound.task_id, now_unix_ms())
    {
        finish_without_candidate(state, inbound, sid, Some(PROJECTION_UNAVAILABLE)).await?;
        return Err(error);
    }
    if let Err(error) = send(state, inbound, req.status, sid, Packet::Exited).await {
        finish_without_candidate(state, inbound, sid, Some(EXIT_DELIVERY_FAILED)).await?;
        return Err(error);
    }
    let verification = match verify {
        Some(cmd) => Some(run_verify_cmd(ws, cmd, DEFAULT_VERIFY_TIMEOUT_SECS).await),
        None => None,
    };
    let fingerprint = evidence::fingerprint(
        ws,
        None,
        verification
            .as_ref()
            .and_then(|v| v.exit_code.map(|c| (c, v.stderr_tail.as_str()))),
    )
    .await;
    send(
        state,
        inbound,
        req.status,
        sid,
        Packet::Finished {
            verification,
            fingerprint,
        },
    )
    .await
}

pub(super) async fn receive(
    state: &Arc<HubState>,
    task: &GoalTask,
    run: &GoalLoopState,
    status: GoalTaskStatus,
    data: Option<&str>,
    sid: Option<String>,
) -> Result<()> {
    let invalid = || FlockError::InvalidRequest("invalid remote loop receipt".into());
    if !is_loop(remote_task_id(task))
        || task.status != GoalTaskStatus::Running
        || !state
            .store
            .resolve_peer(&task.assignee_peer)?
            .is_some_and(|p| matches!(p.endpoint, PeerEndpoint::Remote { .. }))
        || !matches!(status, GoalTaskStatus::Continue | GoalTaskStatus::Done)
    {
        return Err(invalid());
    }
    let packet: Packet =
        serde_json::from_str(data.filter(|s| s.len() <= 512 * 1024).ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
    let detail = state
        .store
        .get_goal_detail(&task.goal_id)?
        .ok_or_else(invalid)?;
    if loops::stop_reason(&detail.goal, run).is_some() {
        return Err(invalid());
    }
    match packet {
        Packet::Reported { mut report } if report.status == status => {
            report.session_id = sid;
            loops::accept_report(state, task, run, report)?;
        }
        Packet::Exited if run.report.as_ref().is_some_and(|r| r.status == status) => {
            if matches!(
                run.phase,
                GoalLoopPhase::AwaitingWorker | GoalLoopPhase::Verifying
            ) {
                return Ok(());
            }
            if run.phase != GoalLoopPhase::Settling {
                return Err(invalid());
            }
            let mut next = run.clone();
            next.phase = GoalLoopPhase::AwaitingWorker;
            let now = now_unix_ms();
            state
                .store
                .extend_attempt_lease(&task.id, Some(task.attempt), now + 180_000, now)?;
            let detail = state.store.set_loop_phase(task, &next, now)?;
            state.broadcast_ui(WsUiEvent::GoalUpdated(detail));
        }
        Packet::Finished {
            verification,
            fingerprint,
        } if run.phase == GoalLoopPhase::AwaitingWorker
            && run.report.as_ref().is_some_and(|r| r.status == status) =>
        {
            let expected = task.projection.is_none()
                && task.verify_cmd.is_some()
                && status == GoalTaskStatus::Done;
            if expected != verification.is_some()
                || verification.as_ref().is_some_and(|v| {
                    v.passed != (v.exit_code == Some(0) && !v.timed_out)
                        || v.output_tail.len() > MAX_VERIFY_OUTPUT_BYTES
                        || v.stderr_tail.len() > MAX_VERIFY_OUTPUT_BYTES
                })
                || fingerprint
                    .as_ref()
                    .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(invalid());
            }
            let result = RemoteResult {
                verification,
                fingerprint,
            };
            if task.projection.is_none() {
                return loops::finish_turn(state, &detail.goal, task, run, "", Some(result)).await;
            }
            // Persist receipt before returning the RPC. A slow sync or local
            // verifier must not tie up the worker callback. Never replay a
            // partially applied projection on restart; the lease fences it.
            let mut next = run.clone();
            next.phase = GoalLoopPhase::Verifying;
            let queued = state.store.set_loop_phase(task, &next, now_unix_ms())?;
            state.broadcast_ui(WsUiEvent::GoalUpdated(queued));
            let state = Arc::clone(state);
            let task = task.clone();
            tokio::spawn(async move {
                let _permit = state.hub_inbox.goal_operations.enter(&task.id).await;
                let Ok(Some(current)) = state.store.get_goal_task(&task.id) else {
                    return;
                };
                if current.status != GoalTaskStatus::Running
                    || current.attempt != task.attempt
                    || current.loop_state.as_ref() != Some(&next)
                {
                    return;
                }
                if let Err(error) =
                    loops::finish_turn(&state, &detail.goal, &current, &next, "", Some(result))
                        .await
                {
                    tracing::error!(task_id=%current.id,%error,"projection settlement failed");
                }
            });
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

pub(super) async fn sync_projection(
    state: &Arc<HubState>,
    goal: &Goal,
    task: &GoalTask,
) -> Result<String> {
    let proj = task
        .projection
        .as_ref()
        .ok_or_else(|| FlockError::InvalidRequest("missing projection".into()))?;
    let id = &proj.projection_id;
    check_task_projection(state, goal, task)?;
    let (rec, _) = crate::workspace_sync::pull_candidate_for_projection(state, id).await?;
    if !state
        .federation
        .config_snapshot()
        .await
        .projection_auto_apply
        || rec.head_revision.as_ref() != Some(&proj.base_revision)
        || rec
            .origin_workspace
            .as_deref()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .map(|p| strip_windows_verbatim_prefix(&p.to_string_lossy()))
            .as_deref()
            != Some(&goal.canonical_workspace)
        || !state
            .store
            .get_goal_task(&task.id)?
            .is_some_and(|t| t.attempt == task.attempt && t.status == GoalTaskStatus::Running)
        || task
            .loop_state
            .as_ref()
            .and_then(|r| loops::stop_reason(goal, r))
            .is_some()
    {
        return Err(FlockError::InvalidRequest(
            "projection needs review before apply".into(),
        ));
    }
    let result = crate::workspace_sync::apply_origin_candidate(state, id)?;
    if !result.applied || !result.conflicts.is_empty() {
        return Err(FlockError::InvalidRequest("projection conflict".into()));
    }
    crate::workspace_sync::notify_worker_promote_revision(
        state,
        &rec,
        &result.revision,
        Some(remote_task_id(task)),
    )
    .await?;
    Ok(result.revision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn rejected_completion_releases_the_writer_even_when_origin_is_offline() {
        let state = HubState::new(flock_store::FlockStore::open_in_memory().unwrap());
        let store = &state.store;
        let dir = tempfile::tempdir().unwrap();
        let now = now_unix_ms();
        store
            .upsert_workspace_projection(
                &serde_json::from_value(json!({
                    "id":"project", "role":"worker", "origin_node_id":"origin",
                    "status":"ready", "created_at":now, "updated_at":now
                }))
                .unwrap(),
            )
            .unwrap();
        let workspace = dir.path().to_str().unwrap();
        for (attempt, path, cmd) in [
            (1, None, None),
            (2, Some(workspace), Some("unused")),
            (3, Some(workspace), None),
        ] {
            let inbound = FederationInboundTask {
                task_id: format!("work-attempt-{attempt}-loop"),
                origin_node_id: "origin".into(),
                origin_goal_id: "goal".into(),
                origin_room_id: "room".into(),
                origin_callback_url: None,
                origin_callback_token: None,
                remote_peer_id: "worker".into(),
                local_room_id: "local".into(),
                worker_session_id: None,
                workspace_path: path.map(str::to_owned),
                verify_cmd: cmd.map(str::to_owned),
                awaiting_input: false,
                created_at: now,
            };
            let id = &inbound.task_id;
            store.upsert_federation_inbound_task(&inbound).unwrap();
            let report = serde_json::from_value(json!({"status":"done"})).unwrap();
            store.save_inbound_loop_report(id, now, &report).unwrap();
            store.try_acquire_projection_lock("project", id, 60_000).unwrap().unwrap();
            assert!(finish(&state, &inbound, None).await.is_err());
            assert_eq!(store.renew_projection_locks_by_holder(id, 60_000).unwrap(), 0);
        }
    }
}
