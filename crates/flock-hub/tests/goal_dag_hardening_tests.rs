use flock_core::{
    CreateGoalRequest, FlockError, GoalControlRequest, GoalDetail, GoalStatus, GoalTask,
    GoalTaskInput, GoalTaskReportRequest, GoalTaskStatus as Task, Result, now_unix_ms,
};
use flock_hub::HubState;
use flock_hub::goal::{
    CallerIdentity, MAX_GOAL_NESTING_DEPTH, MAX_TASKS_PER_GOAL, MAX_TEXT_FIELD_BYTES,
    handle_goal_control, handle_task_report, handle_task_turn_finished, validate_and_create_goal,
};
use flock_store::FlockStore;
use std::sync::{Arc, Barrier};

struct Fixture {
    state: Arc<HubState>,
    dir: tempfile::TempDir,
}

fn task(key: &str, deps: &[&str], lock: Option<&str>) -> GoalTaskInput {
    GoalTaskInput {
        loop_config: None,
        key: key.into(),
        title: key.into(),
        instruction: format!("Check {key}"),
        assignee_peer: "claude".into(),
        blocked_by: deps.iter().map(|s| s.to_string()).collect(),
        workspace_path: None,
        projection: None,
        lock_key: lock.map(str::to_owned),
        verify_cmd: None,
        model: None,
    }
}

fn control(action: &str, id: Option<&str>, text: Option<&str>) -> GoalControlRequest {
    GoalControlRequest {
        action: action.into(),
        task_id: id.map(str::to_owned),
        text: text.map(str::to_owned),
        from_peer: None,
    }
}

impl Fixture {
    fn new() -> Self {
        Self {
            state: HubState::new(FlockStore::open_in_memory().unwrap()),
            dir: tempfile::tempdir().unwrap(),
        }
    }

    async fn create(&self, tasks: Vec<GoalTaskInput>, parent: Option<&str>) -> Result<GoalDetail> {
        validate_and_create_goal(
            &self.state,
            &CallerIdentity::Peer("antigravity".into()),
            CreateGoalRequest {
                title: "DAG".into(),
                description: "Exercise scheduling".into(),
                acceptance: None,
                workspace_path: self.dir.path().to_string_lossy().into_owned(),
                from_peer: None,
                from_session: None,
                callback_mode: None,
                lease_timeout_secs: Some(60),
                parent_goal_id: parent.map(str::to_owned),
                parent_task_id: None,
                tasks,
            },
        )
        .await
    }

    async fn goal(&self, tasks: Vec<GoalTaskInput>) -> GoalDetail {
        self.create(tasks, None).await.unwrap()
    }

    fn get(&self, id: &str) -> GoalDetail {
        self.state.store.get_goal_detail(id).unwrap().unwrap()
    }

    fn claim(&self) -> Vec<GoalTask> {
        self.state
            .store
            .claim_next_ready_tasks(now_unix_ms(), MAX_TASKS_PER_GOAL)
            .unwrap()
            .into_iter()
            .map(|(_, t, _)| t)
            .collect()
    }

    fn held(&self, t: &GoalTask) -> bool {
        self.state
            .store
            .find_held_lock_by_task(&t.id)
            .unwrap()
            .is_some()
    }

    async fn act(&self, goal: &str, req: GoalControlRequest) -> Result<GoalDetail> {
        handle_goal_control(&self.state, &CallerIdentity::Human, goal, req).await
    }

    async fn change(&self, goal: &str, action: &str) -> GoalDetail {
        self.act(goal, control(action, None, None)).await.unwrap()
    }

    fn bind_replacement(&self, t: &GoalTask) -> GoalTask {
        self.state
            .store
            .record_attempt_binding(
                &t.id,
                Some(t.attempt),
                Some(&format!("session-{}", t.attempt)),
                None,
                None,
            )
            .unwrap()
            .unwrap()
    }

    async fn report(&self, t: &GoalTask, status: Task) -> Result<GoalDetail> {
        handle_task_report(
            &self.state,
            &CallerIdentity::Peer(t.assignee_peer.clone()),
            &t.id,
            GoalTaskReportRequest {
                handoff: None,
                status,
                summary: Some("worker result".into()),
                question: (status == Task::NeedsInput).then(|| "Which path?".into()),
                session_id: t
                    .worker_session_id
                    .clone()
                    .or_else(|| Some(format!("session-{}", t.attempt))),
                from_peer: None,
            },
        )
        .await
    }
}

fn chain(n: usize) -> Vec<GoalTaskInput> {
    (0..n)
        .map(|i| {
            let mut t = task(&i.to_string(), &[], None);
            if i > 0 {
                t.blocked_by.push((i - 1).to_string());
            }
            t
        })
        .collect()
}

#[tokio::test]
async fn invalid_dags_have_no_side_effects_and_limits_precede_peer_resolution() {
    let f = Fixture::new();
    let mut cycle = chain(MAX_TASKS_PER_GOAL);
    cycle[0]
        .blocked_by
        .push((MAX_TASKS_PER_GOAL - 1).to_string());
    let mut huge = chain(4096);
    huge[0].assignee_peer = "unknown-worker".into();
    for (tasks, message) in [
        (vec![], "at least one"),
        (vec![task("a", &[" a "], None)], "itself"),
        (
            vec![task("a", &["b"], None), task("b", &["a"], None)],
            "cycle",
        ),
        (cycle, "cycle"),
        (
            vec![task("a", &[], None), task(" a ", &[], None)],
            "duplicate",
        ),
        (vec![task("a", &["missing"], None)], "unknown blocked_by"),
        (vec![task("a", &[" "], None)], "blocked_by"),
        (chain(MAX_TASKS_PER_GOAL + 1), "cannot exceed"),
        (huge, "cannot exceed"),
    ] {
        let error = f.create(tasks, None).await.unwrap_err();
        assert!(
            matches!(error, FlockError::InvalidRequest(ref m) if m.contains(message)),
            "{error:?}"
        );
    }
    assert!(f.state.store.list_goal_details(None).unwrap().is_empty());
    let full = f.goal(chain(MAX_TASKS_PER_GOAL)).await;
    assert_eq!(full.tasks.len(), MAX_TASKS_PER_GOAL);
    assert_eq!(f.claim().len(), 1);
}

#[tokio::test]
async fn diamond_deduplicates_edges_and_waits_for_both_parents() {
    let f = Fixture::new();
    let d = f
        .goal(vec![
            task("end", &["b", "c", " b "], None),
            task("b", &["a"], Some("b")),
            task("c", &["a"], Some("c")),
            task("a", &[], None),
        ])
        .await;
    assert_eq!(d.tasks[0].blocked_by, ["b", "c"]);
    let root = f.claim();
    assert_eq!(root.len(), 1);
    f.report(&root[0], Task::Done).await.unwrap();
    let branches = f.claim();
    assert_eq!(branches.len(), 2);
    f.report(&branches[0], Task::Done).await.unwrap();
    assert!(f.claim().is_empty());
    f.report(&branches[1], Task::Done).await.unwrap();
    let end = f
        .state
        .store
        .claim_next_ready_tasks(now_unix_ms(), 3)
        .unwrap();
    assert_eq!(end.len(), 1);
    assert_eq!(end[0].1.key, "end");
    assert_eq!(end[0].2.len(), 2);
    assert_eq!(
        f.report(&end[0].1, Task::Done).await.unwrap().goal.status,
        GoalStatus::Completed
    );
}

#[tokio::test]
async fn concurrent_claims_have_one_owner_and_independent_keys_progress() {
    let f = Fixture::new();
    for _ in 0..6 {
        f.goal(vec![task("same", &[], Some("shared"))]).await;
    }
    let parallel = f
        .goal(vec![
            task("other", &[], Some("other")),
            task("default", &[], None),
        ])
        .await;
    let gate = Barrier::new(12);
    let claimed: Vec<_> = std::thread::scope(|scope| {
        let jobs: Vec<_> = (0..12)
            .map(|_| {
                scope.spawn(|| {
                    gate.wait();
                    f.state
                        .store
                        .claim_next_ready_tasks(now_unix_ms(), 1)
                        .unwrap()
                })
            })
            .collect();
        jobs.into_iter()
            .flat_map(|job| job.join().unwrap())
            .collect()
    });
    assert_eq!(claimed.len(), 3);
    assert!(parallel.tasks.iter().all(|t| f.held(t)));
    let owners: Vec<_> = claimed.iter().filter(|(_, t, _)| t.key == "same").collect();
    assert_eq!(owners.len(), 1);
    let (_, owner, _) = owners[0];
    assert!(f.held(owner));
    let holder = format!("{}:{}", owner.goal_id, owner.id);
    let all = f.state.store.list_goal_details(None).unwrap();
    let waiting: Vec<_> = all
        .iter()
        .flat_map(|d| &d.tasks)
        .filter(|t| t.status == Task::Pending)
        .collect();
    assert_eq!(waiting.len(), 5);
    assert!(
        waiting
            .iter()
            .all(|t| t.blocked_by_lock_holder.as_ref() == Some(&holder))
    );
    for action in ["answer", "retry", "approve", "renew_lease"] {
        assert!(
            f.act(
                &parallel.goal.id,
                control(action, Some(&owner.id), Some("ok"))
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        f.get(&parallel.goal.id)
            .tasks
            .iter()
            .filter(|t| t.status == Task::Running)
            .count(),
        2
    );
    f.report(owner, Task::Done).await.unwrap();
    assert!(!f.held(owner));
    assert_eq!(f.claim().len(), 1);
    assert_eq!(
        f.get(&parallel.goal.id)
            .tasks
            .iter()
            .filter(|t| t.status == Task::Done)
            .count(),
        0
    );
}

#[tokio::test]
async fn pause_interrupts_and_requeues_only_running_work_without_duplicate_events() {
    let f = Fixture::new();
    let d = f
        .goal(vec![
            task("first", &[], None),
            task("mid", &["first"], Some("build")),
            task("last", &["mid"], None),
        ])
        .await;
    let id = &d.goal.id;
    f.report(&f.claim()[0], Task::Done).await.unwrap();
    let running = f.claim().pop().unwrap();
    let other = f.goal(vec![task("mid", &[], Some("build"))]).await;
    let paused = f.change(id, "pause").await;
    assert!(!f.held(&running));
    assert_eq!(paused.tasks[0].status, Task::Done);
    assert_eq!(paused.tasks[1].status, Task::Pending);
    assert_eq!(paused.tasks[1].lease_expires_at, None);
    assert!(f.report(&running, Task::Done).await.is_err());
    assert_eq!(paused, f.change(id, "pause").await);
    let contender = f.claim();
    assert_eq!(contender.len(), 1);
    assert_eq!(contender[0].goal_id, other.goal.id);
    f.report(&contender[0], Task::Done).await.unwrap();
    assert!(f.claim().is_empty());
    let resumed = f.change(id, "resume").await;
    assert_eq!(resumed, f.change(id, "resume").await);
    let retried = f.claim();
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].id, running.id);
    assert_eq!(retried[0].attempt, 2);
    f.report(&f.bind_replacement(&retried[0]), Task::Done)
        .await
        .unwrap();
    assert_eq!(f.claim()[0].key, "last");
}

#[tokio::test]
async fn nested_pause_resume_preserves_independent_pause_and_cancel_stays_in_subtree() {
    let f = Fixture::new();
    let root = f.goal(vec![task("a", &[], Some("root"))]).await;
    let id = &root.goal.id;
    let child = f
        .create(vec![task("a", &[], Some("child"))], Some(id))
        .await
        .unwrap();
    let child_id = &child.goal.id;
    let leaf = f
        .create(vec![task("a", &[], Some("leaf"))], Some(child_id))
        .await
        .unwrap();
    let sibling = f
        .create(vec![task("a", &[], Some("sibling"))], Some(id))
        .await
        .unwrap();
    assert_eq!(f.claim().len(), 4);
    f.change(&sibling.goal.id, "pause").await;
    f.change(id, "pause").await;
    for d in [&root, &child, &leaf, &sibling] {
        assert_eq!(f.get(&d.goal.id).goal.status, GoalStatus::Paused);
        assert!(!f.held(&d.tasks[0]));
    }
    assert!(
        f.act(child_id, control("resume", None, None))
            .await
            .is_err()
    );
    assert!(f.claim().is_empty());
    f.change(id, "resume").await;
    assert_eq!(f.get(&sibling.goal.id).goal.status, GoalStatus::Paused);
    assert_eq!(f.claim().len(), 3);
    let before = f.get(id);
    f.change(child_id, "cancel").await;
    assert_eq!(f.get(id), before);
    assert!(f.held(&root.tasks[0]));
    assert_eq!(f.get(&leaf.goal.id).goal.status, GoalStatus::Cancelled);
    assert_eq!(f.get(&sibling.goal.id).goal.status, GoalStatus::Paused);
    f.change(id, "cancel").await;
    assert_eq!(f.get(&sibling.goal.id).goal.status, GoalStatus::Cancelled);
    assert!(!f.held(&root.tasks[0]));
}

#[tokio::test]
async fn maximum_nesting_depth_and_parent_approval_gate() {
    let f = Fixture::new();
    let mut pending = task("a", &[], None);
    pending.verify_cmd = Some("echo check".into());
    let blocked = f.goal(vec![pending]).await;
    assert!(f.create(chain(1), Some(&blocked.goal.id)).await.is_err());
    let root = f.goal(chain(1)).await;
    let mut current = root.goal.id.clone();
    for depth in 1..=MAX_GOAL_NESTING_DEPTH {
        let next = f.create(chain(1), Some(&current)).await.unwrap();
        assert_eq!(next.goal.depth, depth);
        assert_eq!(next.goal.root_goal_id.as_ref(), Some(&root.goal.id));
        current = next.goal.id;
    }
    assert!(
        f.create(chain(1), Some(&current))
            .await
            .unwrap_err()
            .to_string()
            .contains("depth")
    );
    f.change(&root.goal.id, "cancel").await;
    assert_eq!(f.get(&current).goal.status, GoalStatus::Cancelled);
    assert!(f.create(chain(1), Some(&current)).await.is_err());
}

#[tokio::test]
async fn approval_gate_skip_and_cancellation_are_explicit() {
    let f = Fixture::new();
    let mut t = task("verify", &[], None);
    t.verify_cmd = Some("echo check".into());
    let d = f.goal(vec![t.clone()]).await;
    let id = &d.goal.id;
    assert_eq!(d.goal.status, GoalStatus::PendingApproval);
    assert!(f.claim().is_empty());
    assert!(f.report(&d.tasks[0], Task::Done).await.is_err());
    for action in ["approve", "skip_verify"] {
        assert!(
            handle_goal_control(
                &f.state,
                &CallerIdentity::Peer("antigravity".into()),
                id,
                control(action, None, None)
            )
            .await
            .is_err()
        );
    }
    for action in ["pause", "resume"] {
        assert!(f.act(id, control(action, None, None)).await.is_err());
    }
    assert_eq!(d, f.get(id));
    let cancelled = f.change(id, "cancel").await;
    assert_eq!(cancelled.tasks[0].status, Task::Cancelled);
    assert!(f.act(id, control("approve", None, None)).await.is_err());
    assert!(f.claim().is_empty());
    let skip = f.goal(vec![t.clone()]).await;
    assert_eq!(
        f.change(&skip.goal.id, "skip_verify").await.tasks[0].verify_cmd,
        None
    );
    assert_eq!(f.claim().len(), 1);
    f.change(&skip.goal.id, "cancel").await;
    let approved = f.goal(vec![t]).await;
    let approved = f.change(&approved.goal.id, "approve").await;
    assert!(approved.tasks[0].verify_cmd.is_some());
    assert!(
        f.act(&approved.goal.id, control("approve", None, None))
            .await
            .is_err()
    );
    assert_eq!(f.claim().len(), 1);
}

#[tokio::test]
async fn answer_limits_are_utf8_bytes_and_queued_answer_resumes_once() {
    let f = Fixture::new();
    let d = f.goal(chain(2)).await;
    let id = &d.goal.id;
    let t = f.claim().pop().unwrap();
    f.report(&t, Task::NeedsInput).await.unwrap();
    assert!(!f.held(&t));
    let waiter = f.goal(chain(1)).await;
    assert_eq!(f.claim()[0].goal_id, waiter.goal.id);
    let question = f.get(id);
    let exact = "é".repeat(MAX_TEXT_FIELD_BYTES / 2);
    for invalid in [String::new(), " \n ".into(), format!("{exact}x")] {
        let err = f
            .act(id, control("answer", Some(&t.id), Some(&invalid)))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("answer"));
        assert_eq!(f.get(id), question);
    }
    let answer = control("answer", Some(&t.id), Some(&exact));
    let queued = f.act(id, answer.clone()).await.unwrap();
    assert_eq!(queued.tasks[0].status, Task::Pending);
    assert_eq!(
        queued.tasks[0].pending_answer.as_deref(),
        Some(exact.as_str())
    );
    assert!(f.act(id, answer).await.is_err());
    f.change(id, "pause").await;
    f.change(&waiter.goal.id, "cancel").await;
    assert!(f.claim().is_empty());
    f.change(id, "resume").await;
    let next = f.claim();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].id, t.id);
    assert_eq!(next[0].attempt, 2);
    assert_eq!(next[0].pending_answer.as_deref(), Some(exact.as_str()));
    f.report(&next[0], Task::Done).await.unwrap();
    assert_eq!(f.claim()[0].key, "1");
}

#[tokio::test]
async fn failed_retry_preserves_audit_and_only_success_opens_downstream() {
    let f = Fixture::new();
    let d = f.goal(chain(3)).await;
    let t = f.claim().pop().unwrap();
    let failed = f.report(&t, Task::Failed).await.unwrap();
    assert_eq!(failed.goal.status, GoalStatus::Failed);
    assert!(!f.held(&t));
    assert!(f.claim().is_empty());
    let queued = f
        .act(&d.goal.id, control("retry", Some(&t.id), None))
        .await
        .unwrap();
    assert_eq!(queued.tasks[0].retry_count, 1);
    assert_eq!(queued.tasks[0].attempt, 1);
    assert_eq!(queued.tasks[0].worker_session_id, None);
    assert_eq!(queued.tasks[0].summary, None);
    assert!(queued.recent_events.iter().any(|e| e.kind == "failed"));
    assert!(queued.recent_events.iter().any(|e| e.kind == "retried"));
    let next = f.claim();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].attempt, 2);
    assert_eq!(next[0].id, t.id);
    f.report(&f.bind_replacement(&next[0]), Task::Done)
        .await
        .unwrap();
    let downstream = f.claim();
    assert_eq!(downstream.len(), 1);
    assert_eq!(downstream[0].key, "1");
}

#[tokio::test]
async fn expired_lease_releases_lock_but_late_report_cannot_approve_it() {
    let f = Fixture::new();
    let d = f.goal(chain(2)).await;
    let t = f.claim().pop().unwrap();
    let waiter = f.goal(chain(1)).await;
    let until = t.lease_expires_at.unwrap();
    assert!(
        f.state
            .store
            .expire_stale_leases(until - 1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.state.store.expire_stale_leases(until).unwrap().len(), 1);
    assert!(!f.held(&t));
    assert_eq!(f.claim()[0].goal_id, waiter.goal.id);
    let review = f.get(&d.goal.id);
    assert_eq!(review.tasks[0].status, Task::NeedsReview);
    assert!(f.report(&t, Task::Done).await.is_err());
    assert_eq!(f.get(&d.goal.id), review);
    let approved = f
        .act(&d.goal.id, control("approve", Some(&t.id), Some("checked")))
        .await
        .unwrap();
    assert_eq!(approved.tasks[0].status, Task::Done);
    assert!(f.claim().is_empty());
    f.change(&waiter.goal.id, "cancel").await;
    assert_eq!(f.claim()[0].key, "1");
}

#[tokio::test]
async fn cancel_mixed_states_is_idempotent_and_late_operations_do_not_mutate_tasks() {
    let f = Fixture::new();
    let d = f
        .goal(vec![
            task("done", &[], Some("done")),
            task("input", &[], Some("input")),
            task("review", &[], Some("review")),
            task("live", &[], Some("live")),
            task("queued", &["live"], None),
        ])
        .await;
    let id = &d.goal.id;
    let claims = f.claim();
    assert_eq!(claims.len(), 4);
    f.report(&claims[0], Task::Done).await.unwrap();
    f.report(&claims[1], Task::NeedsInput).await.unwrap();
    handle_task_turn_finished(&f.state, &claims[2].id, "please review").await;
    assert_eq!(f.get(id).tasks[2].status, Task::NeedsReview);
    let cancelled = f.change(id, "cancel").await;
    assert_eq!(cancelled.tasks[0].status, Task::Done);
    assert!(
        cancelled.tasks[1..]
            .iter()
            .all(|t| t.status == Task::Cancelled && !f.held(t) && t.lease_expires_at.is_none())
    );
    let count = f
        .state
        .store
        .list_room_messages(&d.goal.room_id, 100)
        .unwrap()
        .len();
    assert_eq!(f.change(id, "cancel").await, cancelled);
    assert_eq!(
        f.state
            .store
            .list_room_messages(&d.goal.room_id, 100)
            .unwrap()
            .len(),
        count
    );
    assert!(f.report(&claims[3], Task::Done).await.is_err());
    check_terminal(&f, &cancelled).await;
}

async fn check_terminal(f: &Fixture, d: &GoalDetail) {
    let id = &d.goal.id;
    for action in ["pause", "resume", "cancel"] {
        let _ = f.act(id, control(action, None, None)).await;
        assert_eq!(f.get(id), *d);
    }
    for task in &d.tasks {
        for action in ["approve", "answer", "retry"] {
            assert!(
                f.act(id, control(action, Some(&task.id), Some("ok")))
                    .await
                    .is_err()
            );
        }
    }
    assert_eq!(f.get(id), *d);
    assert!(f.claim().is_empty());
}

#[tokio::test]
async fn completed_goal_never_regresses_on_repeated_controls() {
    let f = Fixture::new();
    f.goal(chain(1)).await;
    let completed = f.report(&f.claim()[0], Task::Done).await.unwrap();
    assert_eq!(completed.goal.status, GoalStatus::Completed);
    check_terminal(&f, &completed).await;
}

#[tokio::test]
async fn room_scopes_reused_worker_sessions_before_task_lookup() {
    let f = Fixture::new();
    let a = f.goal(vec![task("work", &[], Some("left"))]).await;
    let b = f.goal(vec![task("work", &[], Some("right"))]).await;
    assert_eq!(f.claim().len(), 2);
    let store = &f.state.store;
    for d in [&a, &b] {
        store
            .record_task_dispatch_binding(&d.tasks[0].id, Some("reused"), None, None)
            .unwrap()
            .unwrap();
    }
    assert!(
        store
            .find_running_task_by_worker_session("claude", "reused", None)
            .unwrap()
            .is_none()
    );
    for d in [&a, &b] {
        let (goal, t) = store
            .find_running_task_by_worker_session("claude", "reused", Some(&d.goal.room_id))
            .unwrap()
            .unwrap();
        assert_eq!(goal.id, d.goal.id);
        assert_eq!(t.id, d.tasks[0].id);
    }
}

#[tokio::test]
async fn delayed_attempt_and_cleanup_cannot_touch_the_new_lock_or_session() {
    let f = Fixture::new();
    let d = f.goal(chain(1)).await;
    let t = f.claim().pop().unwrap();
    let store = &f.state.store;
    let (_, stopping) = store
        .control_goal_tree_mark_only(&d.goal.id, "pause", None, now_unix_ms())
        .unwrap();
    assert_eq!(stopping.len(), 1);
    assert!(f.held(&t));
    f.change(&d.goal.id, "resume").await;
    assert!(f.claim().is_empty());
    store.release_stopped_task_locks(&stopping).unwrap();
    let next = f.claim().pop().unwrap();
    assert_eq!(next.attempt, t.attempt + 1);
    store.release_stopped_task_locks(&stopping).unwrap();
    assert!(
        store
            .record_attempt_binding(&t.id, Some(t.attempt), Some("previous"), None, None)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .transition_attempt_and_release_lock(
                &t.id,
                Some(t.attempt),
                &[Task::Running],
                Task::Done,
                None,
                None,
                None,
                true,
                "reported",
                "stale",
                now_unix_ms()
            )
            .unwrap()
            .is_none()
    );
    assert!(f.held(&next));
    assert_eq!(f.get(&d.goal.id).tasks[0], next);
}

#[tokio::test]
async fn renew_then_expire_defers_reassignment_until_worker_shutdown() {
    let f = Fixture::new();
    let d = f.goal(chain(1)).await;
    let t = f.claim().pop().unwrap();
    let other = f.goal(chain(1)).await;
    let expiry = t.lease_expires_at.unwrap();
    let store = &f.state.store;
    store
        .extend_task_lease(&t.id, expiry + 1000, now_unix_ms())
        .unwrap();
    assert!(
        store
            .expire_stale_leases_mark_only(expiry)
            .unwrap()
            .is_empty()
    );
    let mut expired = store.expire_stale_leases_mark_only(expiry + 1000).unwrap();
    assert_eq!(expired.len(), 1);
    assert!(f.held(&t));
    for action in ["approve", "retry"] {
        assert!(
            f.act(&d.goal.id, control(action, Some(&t.id), None))
                .await
                .is_err()
        );
    }
    assert!(f.claim().is_empty());
    store
        .release_stopped_task_locks(&[expired.pop().unwrap().1])
        .unwrap();
    assert_eq!(f.claim()[0].goal_id, other.goal.id);
}

#[tokio::test]
async fn http_and_mcp_reports_check_supplied_goal_before_writing() {
    use serde_json::{Value, json};
    let f = Fixture::new();
    let a = f.goal(vec![task("build", &[], Some("left"))]).await;
    let b = f.goal(vec![task("build", &[], Some("right"))]).await;
    assert_eq!(f.claim().len(), 2);
    let before = f.get(&a.goal.id);
    let task_id = &a.tasks[0].id;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = flock_hub::build_router(f.state.clone())
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let response = client
        .post(format!(
            "http://{addr}/api/v1/goals/{}/tasks/{task_id}/report",
            b.goal.id
        ))
        .json(&json!({"status":"done"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let post = || {
        client
            .post(format!("http://{addr}/mcp?peer=claude"))
            .header("Accept", "application/json, text/event-stream")
    };
    let init = post()
        .json(&json!({
            "jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"goal-dag","version":"1.0"}
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(init.status().is_success());
    let session = init.headers().get("mcp-session-id").cloned();
    let mut call = post();
    if let Some(sid) = session {
        let ready = post()
            .header("mcp-session-id", sid.clone())
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert!(ready.status().is_success());
        call = call.header("mcp-session-id", sid);
    }
    let reply = call
        .json(&json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"flock_goal","arguments":{
                "operation":"report","goal_id":b.goal.id,"task_id":task_id,"status":"done"
            }}
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let body = reply
        .lines()
        .find_map(|line| {
            serde_json::from_str::<Value>(line.strip_prefix("data:").unwrap_or(line).trim()).ok()
        })
        .unwrap();
    assert!(
        body.to_string().contains("does not belong to goal_id"),
        "{body}"
    );
    assert_eq!(f.get(&a.goal.id), before);
    assert!(f.held(&b.tasks[0]));
    server.abort();
}

#[tokio::test]
async fn independently_paused_middle_goal_keeps_its_subtree_until_root_cancel() {
    let f = Fixture::new();
    let root = f.goal(vec![task("root", &[], Some("root"))]).await;
    let child = f
        .create(vec![task("child", &[], Some("child"))], Some(&root.goal.id))
        .await
        .unwrap();
    let leaf = f
        .create(vec![task("leaf", &[], Some("leaf"))], Some(&child.goal.id))
        .await
        .unwrap();
    let done = f
        .create(vec![task("done", &[], Some("done"))], Some(&child.goal.id))
        .await
        .unwrap();
    let claims = f.claim();
    assert_eq!(claims.len(), 4);
    let completed = f
        .report(
            claims.iter().find(|t| t.goal_id == done.goal.id).unwrap(),
            Task::Done,
        )
        .await
        .unwrap();

    f.change(&child.goal.id, "pause").await;
    let paused_child = f.get(&child.goal.id);
    let paused_leaf = f.get(&leaf.goal.id);
    assert_eq!(paused_child.recent_events[0].kind, "paused");
    assert_eq!(paused_leaf.recent_events[0].kind, "paused_by_parent");
    assert_eq!(paused_leaf.recent_events[0].detail, child.goal.id);
    f.change(&root.goal.id, "pause").await;
    assert!(claims.iter().all(|t| !f.held(t)));
    f.change(&root.goal.id, "resume").await;
    assert_eq!(f.get(&child.goal.id), paused_child);
    assert_eq!(f.get(&leaf.goal.id), paused_leaf);
    let resumed = f.claim();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].goal_id, root.goal.id);
    assert!(f.held(&resumed[0]));
    f.change(&root.goal.id, "cancel").await;
    for d in [&root, &child, &leaf] {
        let cancelled = f.get(&d.goal.id);
        assert_eq!(cancelled.goal.status, GoalStatus::Cancelled);
        assert_eq!(cancelled.tasks[0].status, Task::Cancelled);
        assert!(!f.held(&d.tasks[0]));
    }
    assert_eq!(f.get(&done.goal.id), completed);
    assert!(f.claim().is_empty());
}

#[tokio::test]
async fn delayed_turn_end_during_pause_and_reclaim_cannot_finish_the_next_attempt() {
    let f = Fixture::new();
    let mut step = task("work", &[], None);
    step.assignee_peer = "dsh".into();
    let d = f.goal(vec![step]).await;
    let first = f.claim().pop().unwrap();
    let store = &f.state.store;
    let sid = "original-session";
    store
        .record_attempt_binding(&first.id, Some(first.attempt), Some(sid), None, None)
        .unwrap()
        .unwrap();
    f.state
        .gui_turn_settle_ms
        .store(20, std::sync::atomic::Ordering::Relaxed);
    let callback = flock_hub::goal::on_session_turn_completed(
        f.state.clone(),
        "dsh",
        sid,
        Some(&d.goal.room_id),
        "previous output",
    );
    tokio::pin!(callback);
    // Poll once to capture the first attempt and suspend at the GUI settle window.
    tokio::select! {
        biased;
        _ = &mut callback => panic!("expected a pending GUI callback"),
        _ = std::future::ready(()) => {}
    }
    f.change(&d.goal.id, "pause").await;
    f.change(&d.goal.id, "resume").await;
    let next = f.claim().pop().unwrap();
    assert_eq!(next.attempt, first.attempt + 1);
    store
        .record_attempt_binding(
            &next.id,
            Some(next.attempt),
            Some("current-session"),
            None,
            None,
        )
        .unwrap()
        .unwrap();
    let before = f.get(&d.goal.id);
    callback.await;
    assert_eq!(
        f.get(&d.goal.id),
        before,
        "stale GUI callback changed the new attempt"
    );
    flock_hub::goal::handle_remote_task_turn_finished(
        &f.state,
        &next.id,
        Some(sid),
        None,
        Some("late failure"),
    )
    .await;
    assert_eq!(f.get(&d.goal.id), before);
    assert!(f.held(&next));
    let deadline = next.lease_expires_at.unwrap();
    assert!(
        !store
            .extend_attempt_lease(
                &next.id,
                Some(first.attempt),
                deadline + 90000,
                now_unix_ms()
            )
            .unwrap()
    );
    assert!(
        store
            .renew_attempt_lease(
                &d.goal.id,
                &next.id,
                Some(first.attempt),
                180,
                "dsh",
                now_unix_ms()
            )
            .is_err()
    );
    assert_eq!(f.get(&d.goal.id), before);
    assert_eq!(store.expire_stale_leases(deadline).unwrap().len(), 1);
    assert!(!f.held(&next));
    assert_eq!(f.get(&d.goal.id).tasks[0].status, Task::NeedsReview);
    assert!(
        store
            .record_attempt_binding(
                &next.id,
                Some(next.attempt),
                Some("late-session"),
                None,
                None
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.get(&d.goal.id).tasks[0].worker_session_id.as_deref(),
        Some("current-session")
    );
}

#[tokio::test]
async fn unbound_replacement_accepts_cli_report_but_ignores_old_remote_callbacks() {
    let f = Fixture::new();
    let d = f.goal(chain(1)).await;
    let old = f.claim().pop().unwrap();
    f.report(&old, Task::Failed).await.unwrap();
    f.act(&d.goal.id, control("retry", Some(&old.id), None))
        .await
        .unwrap();
    let next = f.claim().pop().unwrap();
    let before = f.get(&d.goal.id);
    assert_eq!(next.attempt, 2);
    assert!(next.worker_session_id.is_none());
    flock_hub::goal::handle_remote_task_turn_finished(
        &f.state,
        &old.id,
        None,
        None,
        Some("old failure"),
    )
    .await;
    flock_hub::goal::handle_remote_task_lease_renew(&f.state, &old.id, Some(600))
        .await
        .unwrap();
    assert_eq!(before, f.get(&d.goal.id));
    assert!(f.held(&next));
    let done = f.report(&next, Task::Done).await.unwrap();
    assert_eq!(done.goal.status, GoalStatus::Completed);
    assert_eq!(done.tasks[0].worker_session_id.as_deref(), Some("session-2"));
    assert!(!f.held(&next));
}

#[tokio::test]
async fn bound_replacement_rejects_conflicts_but_allows_sessionless_renewal_and_report() {
    let f = Fixture::new();
    let d = f.goal(chain(1)).await;
    let old = f.claim().pop().unwrap();
    f.report(&old, Task::Failed).await.unwrap();
    f.act(&d.goal.id, control("retry", Some(&old.id), None))
        .await
        .unwrap();
    let next = f.bind_replacement(&f.claim()[0]);
    let before = f.get(&d.goal.id);
    let caller = CallerIdentity::Peer(next.assignee_peer.clone());
    let req = GoalTaskReportRequest {
        handoff: None,
        status: Task::Done,
        summary: None,
        question: None,
        session_id: None,
        from_peer: None,
    };
    assert!(f.report(&old, Task::Done).await.is_err());
    flock_hub::goal::handle_remote_task_report(
        &f.state,
        &next.id,
        Task::Done,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(before, f.get(&d.goal.id));
    let renewed = handle_goal_control(
        &f.state,
        &caller,
        &d.goal.id,
        control("renew_lease", Some(&next.id), Some("600")),
    )
    .await
    .unwrap();
    assert!(renewed.tasks[0].lease_expires_at > next.lease_expires_at);
    handle_task_turn_finished(&f.state, &next.id, "current output").await;
    assert!(f.state.store.is_turn_end_review(&next.id).unwrap());
    let done = handle_task_report(&f.state, &caller, &next.id, req)
        .await
        .unwrap();
    assert_eq!(done.goal.status, GoalStatus::Completed);
    assert_eq!(done.tasks[0].worker_session_id, next.worker_session_id);
}

#[cfg(unix)]
async fn verifying_task(f: &Fixture) -> GoalTask {
    let mut step = task("verify", &[], None);
    step.verify_cmd = Some(
        "echo run >> runs; while [ ! -e release ]; do sleep 0.1; done; echo finished > finished"
            .into(),
    );
    let d = f.goal(vec![step]).await;
    f.change(&d.goal.id, "approve").await;
    f.claim().pop().unwrap()
}

#[cfg(unix)]
async fn wait_for_verifier(f: &Fixture) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !f.dir.path().join("runs").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn concurrent_done_and_fallback_run_one_verifier() {
    let f = Fixture::new();
    let t = verifying_task(&f).await;
    let release = async {
        wait_for_verifier(&f).await;
        std::fs::write(f.dir.path().join("release"), []).unwrap();
    };
    let (a, b, (), ()) = tokio::join!(
        f.report(&t, Task::Done),
        f.report(&t, Task::Done),
        handle_task_turn_finished(&f.state, &t.id, "fallback"),
        release,
    );
    assert_eq!(a.unwrap().goal.status, GoalStatus::Completed);
    assert_eq!(b.unwrap().goal.status, GoalStatus::Completed);
    assert_eq!(
        std::fs::read_to_string(f.dir.path().join("runs")).unwrap(),
        "run\n"
    );
    assert!(!f.held(&t));
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_and_pause_stop_verification_before_lock_reuse() {
    for action in ["cancel", "pause"] {
        let f = Fixture::new();
        let t = verifying_task(&f).await;
        let contender = f.goal(chain(1)).await;
        let stop = async {
            wait_for_verifier(&f).await;
            assert!(f.held(&t));
            f.change(&t.goal_id, action).await;
            assert_eq!(f.claim()[0].goal_id, contender.goal.id);
            std::fs::write(f.dir.path().join("release"), []).unwrap();
        };
        let (reported, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::join!(f.report(&t, Task::Done), stop)
        })
        .await
        .unwrap();
        assert!(reported.is_err());
        assert!(!f.dir.path().join("finished").exists());
    }
}

#[tokio::test]
async fn remote_replacement_checks_dispatch_id_and_rejects_conflicting_sessions() {
    for (bound, reported, expected) in [
        (None, None, None),
        (None, Some("__new__:placeholder"), None),
        (None, Some("current"), Some("current")),
        (Some("current"), None, Some("current")),
    ] {
        let f = Fixture::new();
        let d = f.goal(chain(1)).await;
        let first = f.claim().pop().unwrap();
        f.report(&first, Task::Failed).await.unwrap();
        f.act(&d.goal.id, control("retry", Some(&first.id), None))
            .await
            .unwrap();
        let next = f.claim().pop().unwrap();
        let remote_id = format!("{}-attempt-{}", next.id, next.attempt);
        f.state
            .store
            .record_attempt_binding(&next.id, Some(next.attempt), bound, None, Some(&remote_id))
            .unwrap()
            .unwrap();
        let before = f.get(&d.goal.id);
        // A stale dispatch ID is always rejected. A bound task also rejects
        // a different concrete session even with the right dispatch ID.
        let rejected_id = if bound.is_some() { &remote_id } else { &first.id };
        flock_hub::goal::handle_remote_task_report(
            &f.state,
            rejected_id,
            Task::Done,
            None,
            None,
            None,
            Some("old".into()),
        )
        .await
        .unwrap();
        assert_eq!(f.get(&d.goal.id), before);
        flock_hub::goal::handle_remote_task_report(
            &f.state,
            &remote_id,
            Task::Done,
            None,
            None,
            None,
            reported.map(str::to_owned),
        )
        .await
        .unwrap();
        let completed = f.get(&d.goal.id);
        assert_eq!(completed.goal.status, GoalStatus::Completed);
        assert_eq!(completed.tasks[0].worker_session_id.as_deref(), expected);
    }
}

#[tokio::test]
async fn submitted_task_without_session_retains_lock_when_stop_is_unconfirmed() {
    let f = Fixture::new();
    let d = f.goal(chain(1)).await;
    let t = f.claim().pop().unwrap();
    f.state
        .store
        .record_attempt_binding(&t.id, Some(t.attempt), None, None, Some("submitted"))
        .unwrap()
        .unwrap();
    let error = f
        .act(&d.goal.id, control("pause", None, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("shutdown not confirmed"));
    assert!(f.held(&t));
    f.goal(chain(1)).await;
    assert!(f.claim().is_empty());
}

#[tokio::test]
async fn simultaneous_retries_requeue_once_and_only_one_claim_wins() {
    let f = Fixture::new();
    let d = f.goal(chain(2)).await;
    let old = f.claim().pop().unwrap();
    f.report(&old, Task::Failed).await.unwrap();
    let req = control("retry", Some(&old.id), None);
    let (left, right) = tokio::join!(f.act(&d.goal.id, req.clone()), f.act(&d.goal.id, req));
    assert_ne!(left.is_ok(), right.is_ok());
    let next = f.claim();
    assert_eq!(next.len(), 1);
    assert_eq!((next[0].attempt, next[0].retry_count), (2, 1));
    assert!(f.claim().is_empty());
    assert!(f.held(&next[0]));
}

#[tokio::test]
async fn contending_goals_drain_without_duplicate_or_starved_owners() {
    let f = Fixture::new();
    for _ in 0..32 {
        f.goal(vec![task("shared", &[], Some("global:build"))])
            .await;
    }
    let mut seen = std::collections::HashSet::new();
    for _ in 0..32 {
        let barrier = Barrier::new(4);
        let mut jobs = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        f.claim()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(jobs.len(), 1);
        let owner = jobs.pop().unwrap();
        assert!(seen.insert(owner.id.clone()));
        assert!(f.held(&owner));
        f.report(&owner, Task::Done).await.unwrap();
        assert!(!f.held(&owner));
    }
    assert!(f.claim().is_empty());
}

#[tokio::test]
async fn reopening_store_preserves_completed_parent_and_expires_child_once() {
    let dir = tempfile::tempdir().unwrap();
    let (id, running) = {
        let mut f = Fixture::new();
        f.state = HubState::new(FlockStore::open(dir.path()).unwrap());
        let d = f.goal(chain(2)).await;
        f.report(&f.claim()[0], Task::Done).await.unwrap();
        (d.goal.id, f.claim().pop().unwrap())
    };
    let store = FlockStore::open(dir.path()).unwrap();
    let until = running.lease_expires_at.unwrap();
    assert!(
        store
            .claim_next_ready_tasks(until - 1, 2)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.expire_stale_leases(until).unwrap().len(), 1);
    assert!(store.expire_stale_leases(until).unwrap().is_empty());
    let detail = store.get_goal_detail(&id).unwrap().unwrap();
    assert_eq!(detail.tasks[0].status, Task::Done);
    assert_eq!(detail.tasks[1].status, Task::NeedsReview);
    assert!(store.find_held_lock_by_task(&running.id).unwrap().is_none());
}

#[tokio::test]
async fn approval_retry_and_cancel_do_not_reopen_terminal_tasks() {
    let f = Fixture::new();
    let d = f.goal(chain(1)).await;
    let t = f.claim().pop().unwrap();
    handle_task_turn_finished(&f.state, &t.id, "review").await;
    let (approve, retry, cancel) = tokio::join!(
        f.act(&d.goal.id, control("approve", Some(&t.id), None)),
        f.act(&d.goal.id, control("retry", Some(&t.id), None)),
        f.act(&d.goal.id, control("cancel", None, None)),
    );
    assert!(approve.is_err() || retry.is_err());
    assert!(cancel.is_ok() || approve.is_ok());
    let final_state = f.get(&d.goal.id);
    assert!(matches!(
        final_state.goal.status,
        GoalStatus::Completed | GoalStatus::Cancelled
    ));
    check_terminal(&f, &final_state).await;
}

#[cfg(unix)]
#[tokio::test]
async fn failed_verification_never_opens_downstream_until_review() {
    let f = Fixture::new();
    let mut tasks = chain(2);
    tasks[0].verify_cmd = Some("exit 1".into());
    let d = f.goal(tasks).await;
    f.change(&d.goal.id, "approve").await;
    let t = f.claim().pop().unwrap();
    let review = f.report(&t, Task::Done).await.unwrap();
    assert_eq!(review.tasks[0].status, Task::NeedsReview);
    assert!(review.tasks[0].verify_output.is_some());
    assert!(f.report(&t, Task::Done).await.is_err());
    assert!(f.claim().is_empty());
    assert!(!f.held(&t));
}
