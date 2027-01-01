use flock_core::{GoalDetail, GoalTask, GoalTaskStatus, now_unix_ms};
use flock_hub::{
    HubState,
    goal::{CallerIdentity, handle_task_report, validate_and_create_goal},
};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::sync::Arc;

struct Fixture {
    state: Arc<HubState>,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let mut state = HubState::new(FlockStore::open_in_memory().unwrap());
        Arc::get_mut(&mut state).unwrap().runtime_adapters.clear();
        Self {
            state,
            dir: tempfile::tempdir().unwrap(),
        }
    }
    async fn create(&self, config: Value, verify: Option<&str>) -> GoalDetail {
        let request = json!({
            "title":"loop","description":"resolve issue","workspace_path":self.dir.path(),
            "tasks":[{"key":"work","instruction":"keep the API stable","assignee_peer":"claude",
              "loop":config,"verify_cmd":verify}]
        });
        validate_and_create_goal(
            &self.state,
            &CallerIdentity::Human,
            serde_json::from_value(request).unwrap(),
        )
        .await
        .unwrap()
    }
    fn claim(&self) -> GoalTask {
        let mut ready = self
            .state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 4)
            .unwrap();
        assert_eq!(ready.len(), 1);
        ready.pop().unwrap().1
    }
    async fn report(&self, t: &GoalTask, payload: Value) -> GoalDetail {
        handle_task_report(
            &self.state,
            &CallerIdentity::Peer(t.assignee_peer.clone()),
            &t.id,
            serde_json::from_value(payload).unwrap(),
        )
        .await
        .unwrap()
    }
}

mod dispatch {
    use super::*;
    use flock_core::{
        AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
        HarnessKind, HarnessRuntimeAdapter, PeerProfile, Result, RunState, SessionFilter,
        SessionRef, SessionStrategy,
    };
    use flock_hub::goal::{on_session_turn_completed, spawn_goal_worker};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::{
        sync::{mpsc, oneshot},
        time::timeout,
    };

    pub(super) struct Turn {
        request: AdapterDispatchRequest,
        pub(super) exit: oneshot::Sender<(&'static str, &'static str)>,
    }
    struct ControlledAdapter(HarnessKind, mpsc::UnboundedSender<Turn>, Arc<AtomicBool>);
    #[async_trait::async_trait]
    impl HarnessRuntimeAdapter for ControlledAdapter {
        fn kind(&self) -> HarnessKind {
            self.0
        }
        fn capabilities(&self) -> AdapterCapabilities {
            AdapterCapabilities {
                supports_cli: true,
                ..Default::default()
            }
        }
        async fn is_online(&self, _: &PeerProfile) -> bool {
            true
        }
        async fn list_sessions(
            &self,
            _: &PeerProfile,
            _: &SessionFilter,
        ) -> Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn resolve_auto_session(
            &self,
            _: &PeerProfile,
            _: &AdapterRoutingContext,
        ) -> Result<Option<String>> {
            Ok(None)
        }
        async fn refresh_session_states(
            &self,
            _: &PeerProfile,
            _: &[String],
        ) -> Result<Vec<SessionRef>> {
            Ok(vec![])
        }
        async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
            Ok(true)
        }
        async fn cancel_session(&self, _: &PeerProfile, _: &str) -> Result<()> {
            self.2.store(true, Ordering::Relaxed);
            Ok(())
        }
        async fn dispatch(
            &self,
            request: AdapterDispatchRequest,
        ) -> Result<AdapterDispatchOutcome> {
            let (exit, rx) = oneshot::channel();
            self.1.send(Turn { request, exit }).unwrap();
            let (channel, sid) = rx
                .await
                .map_err(|_| flock_core::FlockError::Internal("worker connection lost".into()))?;
            Ok(AdapterDispatchOutcome {
                actual_session_id: sid.into(),
                channel: channel.into(),
                delivered: true,
                defer_reason: None,
                direct_reply: None,
                token_usage: None,
            })
        }
    }

    pub(super) fn install_adapters(
        f: &mut Fixture,
    ) -> (mpsc::UnboundedReceiver<Turn>, Arc<AtomicBool>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let state = Arc::get_mut(&mut f.state).unwrap();
        for kind in [
            HarnessKind::Claude,
            HarnessKind::ChatGpt,
            HarnessKind::DshDesktop,
        ] {
            state.runtime_adapters.insert(
                kind,
                Arc::new(ControlledAdapter(kind, tx.clone(), cancelled.clone())),
            );
        }
        state.gui_turn_settle_ms.store(20, Ordering::Relaxed);
        (rx, cancelled)
    }

    struct Worker(Fixture, mpsc::UnboundedReceiver<Turn>, Arc<AtomicBool>);
    impl Worker {
        fn start() -> Self {
            let mut f = Fixture::new();
            let (rx, cancelled) = install_adapters(&mut f);
            spawn_goal_worker(f.state.clone());
            Self(f, rx, cancelled)
        }
        async fn next(&mut self) -> Turn {
            timeout(Duration::from_secs(3), self.1.recv())
                .await
                .expect("worker dispatch")
                .unwrap()
        }
        fn task(&self, id: &str) -> GoalTask {
            self.0.state.store.get_goal_task(id).unwrap().unwrap()
        }
        async fn until(&self, id: &str, check: impl Fn(&GoalTask) -> bool) -> GoalTask {
            timeout(Duration::from_secs(3), async {
                loop {
                    let task = self.task(id);
                    if check(&task) {
                        return task;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("unexpected task {:?}", self.task(id)))
        }
        fn session(&self, peer: &str, sid: &str, run_state: RunState) {
            self.0
                .state
                .store
                .upsert_session(&SessionRef {
                    peer_id: peer.into(),
                    session_id: sid.into(),
                    title: None,
                    workspace_path: None,
                    run_state,
                    updated_at: flock_core::now_unix_secs(),
                    summary: None,
                    stalled: false,
                    busy_since: None,
                })
                .unwrap();
        }
    }

    #[tokio::test]
    async fn settling_never_cancels_a_live_worker() {
        let mut w = Worker::start();
        let goal = w.0.create(json!({"enabled":true}), None).await;
        let id = &goal.tasks[0].id;
        let first = w.next().await;
        let receipt = w.0.report(&w.task(id), json!({
            "status":"continue", "handoff":"check parser", "session_id":"one"
        })).await;
        let reported = &receipt.tasks[0];
        let mut run = reported.loop_state.clone().unwrap();
        run.reported_at = Some(now_unix_ms() - 11_000);
        w.0.state.store.set_loop_phase(reported, &run, now_unix_ms()).unwrap();

        // A dispatch in another workspace proves that the watchdog swept the receipt.
        let other = Fixture { state: w.0.state.clone(), dir: tempfile::tempdir().unwrap() };
        other.create(Value::Null, None).await;
        let _other_turn = w.next().await;
        assert!(!w.2.load(Ordering::Relaxed));
        assert!(!first.exit.is_closed());
        assert_eq!(w.task(id).attempt, 1);
    }

    #[tokio::test]
    async fn blocked_handoff_waits_for_cli_exit_and_resumes_once() {
        let mut w = Worker::start();
        let goal = w.0.create(json!({"enabled":true}), None).await;
        let id = &goal.tasks[0].id;
        let first = w.next().await;
        let task = w.task(id);
        let payload = json!({"status":"continue","handoff":"resume parser","session_id":"one"});
        let receipt = w.0.report(&task, payload.clone()).await;
        let reported = &receipt.tasks[0];
        let mut run = reported.loop_state.clone().unwrap();
        run.reported_at = Some(now_unix_ms() - 20_000);
        let store = &w.0.state.store;
        let lock = store.find_held_lock_by_task(id).unwrap().unwrap();
        store.set_loop_phase(reported, &run, now_unix_ms()).unwrap();
        w.0.state.goal_notify.notify_one();
        let blocked = w.until(id, |t| t.status == GoalTaskStatus::NeedsReview).await;
        assert_eq!(blocked.loop_state.unwrap().stop_reason.as_deref(), Some("shutdown_unconfirmed"));
        assert!(!first.exit.is_closed());
        assert!(!w.2.load(Ordering::Relaxed));
        assert_eq!(store.find_held_lock_by_task(id).unwrap().as_ref(), Some(&lock));
        assert!(store.retry_task_with_guidance(&task.goal_id, id, now_unix_ms(), true, None).is_err());
        for action in ["retry", "approve"] {
            assert!(flock_hub::goal::handle_goal_control(
                &w.0.state, &CallerIdentity::Human, &task.goal_id,
                serde_json::from_value(json!({"action":action, "task_id":id})).unwrap(),
            ).await.is_err());
            assert!(!first.exit.is_closed());
        }
        assert!(handle_task_report(
            &w.0.state, &CallerIdentity::Peer(task.assignee_peer),
            id, serde_json::from_value(payload).unwrap(),
        ).await.is_err());
        flock_hub::goal::handle_task_turn_finished(&w.0.state, id, "premature").await;
        assert_eq!(w.task(id).status, GoalTaskStatus::NeedsReview);
        assert!(w.1.try_recv().is_err());

        first.exit.send(("cli", "one")).unwrap();
        let second = w.next().await;
        assert!(second.request.messages[0].content.contains("resume parser"));
        flock_hub::goal::handle_task_turn_finished(&w.0.state, id, "old").await;
        let resumed = w.task(id);
        assert_eq!(resumed.attempt, 2);
        assert_eq!(resumed.loop_state.unwrap().completed_rounds, 1);
        assert_eq!(w.0.state.store.find_held_lock_by_task(id).unwrap(), Some(lock));
        assert!(w.1.try_recv().is_err());
    }

    #[tokio::test]
    async fn blocked_gui_needs_a_bound_idle_exit_even_after_restart() {
        let mut w = Worker::start();
        let goal = w.0.create(json!({"enabled":true}), None).await;
        let id = &goal.tasks[0].id;
        w.next().await.exit.send(("gui", "one")).unwrap();
        let task = w.until(id, |t| t.delivery_id.is_some()).await;
        w.0.report(&task, json!({"status":"done","session_id":"one"})).await;
        let store = &w.0.state.store;
        store.reconcile_running_tasks_on_boot(now_unix_ms()).unwrap();
        let event = || on_session_turn_completed(
            w.0.state.clone(), &task.assignee_peer, "one", Some(&goal.goal.room_id), ""
        );
        w.session(&task.assignee_peer, "one", RunState::Busy);
        event().await;
        assert_eq!(w.task(id).status, GoalTaskStatus::NeedsReview);
        assert!(store.find_held_lock_by_task(id).unwrap().is_some());
        w.session(&task.assignee_peer, "one", RunState::Idle);
        tokio::join!(event(), event());
        let done = w.task(id);
        assert_eq!(done.status, GoalTaskStatus::Done);
        assert_eq!(done.loop_state.unwrap().completed_rounds, 1);
        assert!(store.find_held_lock_by_task(id).unwrap().is_none());
    }

    #[tokio::test]
    async fn dispatch_failure_after_receipt_does_not_spend_a_round() {
        let mut w = Worker::start();
        let created =
            w.0.create(json!({"enabled":true}), Some("echo unexpected > unexpected"))
                .await;
        let id = &created.tasks[0].id;
        let turn = w.next().await;
        w.0.report(&w.task(id), json!({"status":"done"})).await;
        drop(turn.exit);
        let failed = w.until(id, |t| t.status != GoalTaskStatus::Running).await;
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_some());
        assert_eq!(failed.status, GoalTaskStatus::NeedsReview);
        let run = failed.loop_state.unwrap();
        assert_eq!(run.stop_reason.as_deref(), Some("shutdown_unconfirmed"));
        assert_eq!((run.completed_rounds, run.stagnant_cycles), (0, 0));
        assert!(run.trajectory.is_empty());
        assert!(!w.0.dir.path().join("unexpected").exists());
        assert!(w.1.try_recv().is_err());
        w.0.state.store.reconcile_running_tasks_on_boot(now_unix_ms()).unwrap();
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_some());
    }

    #[tokio::test]
    async fn cli_exit_gates_rotation_verification_and_fresh_dispatch() {
        let mut w = Worker::start();
        let verify = if cfg!(windows) {
            "if exist ready (exit /b 0) else (echo missing artifact 1>&2 & exit /b 7)"
        } else {
            "test -f ready || { echo 'missing artifact' >&2; exit 7; }"
        };
        let goal=w.0.create(json!({"enabled":true,"max_rounds":3,"rotation":[
            {"peer":"claude","role":"implement"},{"peer":"codex","role":"review","model":"review-model"}
        ]}),Some(verify)).await;
        let id = &goal.tasks[0].id;
        let first = w.next().await;
        let t = w.task(id);
        let lock = w.0.state.store.find_held_lock_by_task(id).unwrap().unwrap();
        assert!(
            first.request.messages[0]
                .content
                .contains("Role: implement")
        );
        timeout(
            Duration::from_secs(1),
            w.0.report(
                &t,
                json!({"status":"continue","handoff":"review the parser","session_id":"one"}),
            ),
        )
        .await
        .unwrap();
        w.session(&t.assignee_peer, "one", RunState::Idle);
        on_session_turn_completed(
            w.0.state.clone(),
            &t.assignee_peer,
            "one",
            Some(&goal.goal.room_id),
            "early",
        )
        .await;
        assert_eq!(w.task(id).attempt, 1);
        assert!(w.1.try_recv().is_err());
        first.exit.send(("cli", "one")).unwrap();
        let second = w.next().await;
        let prompt = &second.request.messages[0].content;
        for expected in [
            "Role: review",
            "review the parser",
            "keep the API stable",
            "Loop round 2/3",
            "-attempt-2",
        ] {
            assert!(prompt.contains(expected), "{prompt}");
        }
        assert_eq!(second.request.model.as_deref(), Some("review-model"));
        assert!(second.request.is_new_session);
        assert_ne!(first.request.session_key, second.request.session_key);
        assert_eq!(
            w.0.state.store.find_held_lock_by_task(id).unwrap(),
            Some(lock.clone())
        );
        let caller = CallerIdentity::Peer(second.request.peer.id.clone());
        let done =
            || serde_json::from_value(json!({"status":"done","summary":"candidate"})).unwrap();
        assert!(
            handle_task_report(&w.0.state, &caller, id, done())
                .await
                .is_err()
        );
        handle_task_report(&w.0.state, &caller, &format!("{id}-attempt-2"), done())
            .await
            .unwrap();
        assert_eq!(w.task(id).verify_output, None);
        second.exit.send(("cli", "two")).unwrap();
        let third = w.next().await;
        let prompt = &third.request.messages[0].content;
        for expected in [
            "Role: implement",
            "missing artifact",
            "exit=Some(7)",
            "Loop round 3/3",
            "keep the API stable",
        ] {
            assert!(prompt.contains(expected), "{prompt}");
        }
        assert_eq!(third.request.model, None);
        assert_eq!(
            w.0.state.store.find_held_lock_by_task(id).unwrap(),
            Some(lock)
        );
        std::fs::write(w.0.dir.path().join("ready"), "").unwrap();
        handle_task_report(
            &w.0.state,
            &CallerIdentity::Peer(t.assignee_peer),
            &format!("{id}-attempt-3"),
            done(),
        )
        .await
        .unwrap();
        third.exit.send(("cli", "three")).unwrap();
        let end = w.until(id, |t| t.status == GoalTaskStatus::Done).await;
        assert_eq!(end.loop_state.unwrap().completed_rounds, 3);
        assert!(
            w.0.state
                .store
                .find_held_lock_by_task(id)
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn gui_needs_stable_idle_and_budget_blocks_downstream() {
        let mut w = Worker::start();
        let created=validate_and_create_goal(&w.0.state,&CallerIdentity::Human,serde_json::from_value(json!({
            "title":"loop","description":"review","workspace_path":w.0.dir.path(),
            "tasks":[{"key":"work","assignee_peer":"dsh","instruction":"fix","loop":{"enabled":true,"max_rounds":1}},
                {"key":"ship","assignee_peer":"dsh","instruction":"ship","blocked_by":["work"]}]
        })).unwrap()).await.unwrap();
        let id = &created.tasks.iter().find(|t| t.key == "work").unwrap().id;
        w.next().await.exit.send(("gui", "first")).unwrap();
        let t = w.until(id, |t| t.worker_session_id.is_some()).await;
        w.0.report(&t, json!({"status":"continue","handoff":"pending"}))
            .await;
        let event = || {
            on_session_turn_completed(
                w.0.state.clone(),
                &t.assignee_peer,
                "first",
                Some(&created.goal.room_id),
                "",
            )
        };
        w.session(&t.assignee_peer, "first", RunState::Idle);
        tokio::join!(event(), async {
            tokio::task::yield_now().await;
            w.session(&t.assignee_peer, "first", RunState::Busy);
        });
        assert_eq!(w.task(id).status, GoalTaskStatus::Running);
        w.session(&t.assignee_peer, "first", RunState::Idle);
        event().await;
        let end = w.task(id);
        assert_eq!(end.status, GoalTaskStatus::NeedsReview);
        assert_eq!(
            end.loop_state.unwrap().stop_reason.as_deref(),
            Some("budget_rounds")
        );
        assert!(
            w.0.state
                .store
                .claim_next_ready_tasks(now_unix_ms(), 4)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            w.task(&created.tasks.iter().find(|t| t.key == "ship").unwrap().id)
                .attempt,
            0
        );
        assert!(w.1.try_recv().is_err());
    }

    #[tokio::test]
    async fn failed_report_cannot_release_a_live_writer() {
        let mut w = Worker::start();
        let goal = w.0.create(json!({"enabled":true}), None).await;
        let id = &goal.tasks[0].id;
        let first = w.next().await;
        w.0.report(&w.task(id), json!({"status":"failed","summary":"blocked"})).await;
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_some());
        first.exit.send(("cli", "one")).unwrap();
        let failed = w.until(id, |t| t.status == GoalTaskStatus::Failed).await;
        assert_eq!(failed.loop_state.unwrap().completed_rounds, 0);
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_none());
    }

    #[tokio::test]
    async fn answer_resumes_same_session_and_round() {
        let mut w = Worker::start();
        let created =
            w.0.create(json!({"enabled":true,"max_rounds":1}), None)
                .await;
        let id = &created.tasks[0].id;
        let first = w.next().await;
        w.0.report(
            &w.task(id),
            json!({"status":"needs_input","question":"where?"}),
        )
        .await;
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_some());
        first.exit.send(("cli", "ask")).unwrap();
        let blocked = w.until(id, |t| t.status == GoalTaskStatus::NeedsInput).await;
        assert_eq!(blocked.question.as_deref(), Some("where?"));
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_none());
        flock_hub::goal::handle_goal_control(
            &w.0.state,
            &CallerIdentity::Human,
            &created.goal.id,
            serde_json::from_value(json!({"action":"answer","task_id":id,"text":"in src"}))
                .unwrap(),
        )
        .await
        .unwrap();
        let answer = w.next().await;
        assert!(
            matches!(&answer.request.strategy,SessionStrategy::Existing {session_id,..} if session_id=="ask")
        );
        let prompt = &answer.request.messages[0].content;
        for expected in ["in src", "Loop round 1/1", "-attempt-2"] {
            assert!(prompt.contains(expected));
        }
        let caller = CallerIdentity::Peer(answer.request.peer.id);
        handle_task_report(
            &w.0.state,
            &caller,
            &format!("{id}-attempt-2"),
            serde_json::from_value(json!({"status":"done"})).unwrap(),
        )
        .await
        .unwrap();
        answer.exit.send(("cli", "ask")).unwrap();
        assert_eq!(
            w.until(id, |t| t.status == GoalTaskStatus::Done)
                .await
                .loop_state
                .unwrap()
                .completed_rounds,
            1
        );
    }

    #[tokio::test]
    async fn disabled_keeps_single_dispatch_and_immediate_done() {
        let mut w = Worker::start();
        let created =
            w.0.create(json!({"enabled":false,"max_rounds":0}), None)
                .await;
        let id = &created.tasks[0].id;
        let first = w.next().await;
        assert!(!first.request.messages[0].content.contains("Loop round"));
        let t = w.task(id);
        assert!(t.loop_state.is_none());
        assert!(
            handle_task_report(
                &w.0.state,
                &CallerIdentity::Peer(t.assignee_peer.clone()),
                id,
                serde_json::from_value(json!({"status":"continue","handoff":"more"})).unwrap()
            )
            .await
            .is_err()
        );
        w.0.report(&t, json!({"status":"done"})).await;
        assert_eq!(w.task(id).status, GoalTaskStatus::Done);
        first.exit.send(("cli", "single")).unwrap();
    }

    #[tokio::test]
    async fn explicit_cancel_still_reaches_the_adapter() {
        let mut w = Worker::start();
        let goal = w.0.create(json!({"enabled":true}), None).await;
        let id = &goal.tasks[0].id;
        w.next().await.exit.send(("gui", "one")).unwrap();
        let task = w.until(id, |t| t.delivery_id.is_some()).await;
        w.session(&task.assignee_peer, "one", RunState::Idle);
        w.0.report(&task, json!({"status":"done"})).await;
        flock_hub::goal::handle_goal_control(
            &w.0.state, &CallerIdentity::Human, &task.goal_id,
            serde_json::from_value(json!({"action":"cancel"})).unwrap(),
        ).await.unwrap();
        assert!(w.2.load(Ordering::Relaxed));
        assert_eq!(w.task(id).status, GoalTaskStatus::Cancelled);
        assert!(w.0.state.store.find_held_lock_by_task(id).unwrap().is_none());
    }

    #[tokio::test]
    async fn stop_during_gui_work_does_not_trust_noop_cancel() {
        let mut w = Worker::start();
        let created =
            w.0.create(json!({"enabled":true,"stop_file":"STOP"}), None)
                .await;
        let id = &created.tasks[0].id;
        w.next().await.exit.send(("gui", "busy")).unwrap();
        let t = w.until(id, |t| t.worker_session_id.is_some()).await;
        w.session(&t.assignee_peer, "busy", RunState::Busy);
        std::fs::write(w.0.dir.path().join("STOP"), "").unwrap();
        w.0.state.goal_notify.notify_one();
        let stopped = w
            .until(id, |t| t.status == GoalTaskStatus::NeedsReview)
            .await;
        assert_eq!(stopped.loop_state.unwrap().completed_rounds, 0);
        assert!(
            w.0.state
                .store
                .find_held_lock_by_task(id)
                .unwrap()
                .is_some()
        );
        assert!(w.1.try_recv().is_err());
    }

    #[tokio::test]
    async fn inbound_dispatch_honors_rotation_model() {
        use flock_hub::federation::{FederationCallerContext, handle_federation_rpc};
        let mut w = Worker::start();
        let response = handle_federation_rpc(
            &w.0.state,
            true,
            FederationCallerContext {
                token_id: None,
                verified_node_id: Some("origin"),
                scopes: None,
            },
            "goal_dispatch",
            json!({
                "origin_node_id":"origin","origin_goal_id":"goal","origin_room_id":"room",
                "task_id":"work-attempt-2-loop","task_key":"work","task_title":"review",
                "target_peer_id":"claude","workspace_path":w.0.dir.path(),"prompt_text":"review",
                "lease_timeout_secs":120,"model":"review-model"
            }),
        )
        .await
        .unwrap();
        assert_eq!(response["accepted"], true);
        let dispatched = w.next().await;
        assert_eq!(dispatched.request.model.as_deref(), Some("review-model"));
        dispatched.exit.send(("gui", "worker")).unwrap();
    }
}

#[tokio::test]
async fn projection_ack_promotes_and_unlocks_only_the_matching_live_writer() {
    use flock_hub::{federation::FederationCallerContext, workspace_sync::handle_worker_ack};
    let f = Fixture::new();
    f.state
        .federation
        .update_config(flock_core::UpdateFederationConfigRequest {
            workspace_projection_enabled: Some(true),
            ..Default::default()
        })
        .await
        .unwrap();
    let store = &f.state.store;
    let now = now_unix_ms();
    let base = "rev-0000000000000001";
    let candidate = "rev-0000000000000002";
    let old = "work-attempt-1-loop";
    let current = "work-attempt-2-loop";
    store
        .upsert_workspace_projection(
            &serde_json::from_value(json!({
                "id":"project","role":"worker","origin_node_id":"origin","status":"diff_pending",
                "base_revision":base,"head_revision":base,"candidate_revision":candidate,
                "candidate_manifest_json":"{}","created_at":now,"updated_at":now
            }))
            .unwrap(),
        )
        .unwrap();
    let lease = store
        .try_acquire_projection_lock("project", current, 60000)
        .unwrap()
        .unwrap();
    let ack = |holder: &str, rev: &str| {
        handle_worker_ack(
            &f.state,
            FederationCallerContext {
                token_id: None,
                verified_node_id: Some("origin"),
                scopes: None,
            },
            "project",
            flock_core::ProjectionAckRequest {
                revision: Some(rev.into()),
                promote_revision: Some(rev.into()),
                holder_task_id: Some(holder.into()),
                release_lock: true,
            },
        )
    };
    assert!(ack(old, candidate).await.is_err());
    assert!(ack(current, base).await.is_err());
    assert!(
        !store
            .promote_worker_projection_candidate_cas("project", candidate, now, now + 60000)
            .unwrap(),
        "an unscoped ACK must not promote an active loop writer"
    );
    assert!(
        !store
            .promote_projection_for_holder(
                "project",
                candidate,
                lease.lease_until,
                lease.lease_until + 1,
                Some(current)
            )
            .unwrap()
    );
    assert_eq!(
        store
            .get_workspace_projection("project")
            .unwrap()
            .unwrap()
            .head_revision
            .as_deref(),
        Some(base)
    );
    assert!(
        store
            .try_acquire_projection_lock("project", old, 60000)
            .unwrap()
            .is_none()
    );
    let ok = ack(current, candidate).await.unwrap();
    assert_eq!(ok["promoted"], true);
    assert_eq!(ok["lock_released"], true);
    let promoted = store.get_workspace_projection("project").unwrap().unwrap();
    assert_eq!(promoted.head_revision.as_deref(), Some(candidate));
    assert_eq!(promoted.base_revision, promoted.head_revision);
    assert_eq!(promoted.candidate_revision, None);
    assert!(
        store
            .try_acquire_projection_lock("project", "next", 60000)
            .unwrap()
            .is_some()
    );
    assert!(ack(current, candidate).await.is_err());
    assert!(
        store
            .try_acquire_projection_lock("project", current, 60000)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn restart_does_not_replay_persisted_receipt_or_lose_lock() {
    let home = tempfile::tempdir().unwrap();
    let t = {
        let mut f = Fixture::new();
        f.state = HubState::new(FlockStore::open(home.path()).unwrap());
        Arc::get_mut(&mut f.state).unwrap().runtime_adapters.clear();
        f.create(json!({"enabled":true}), None).await;
        let task = f.claim();
        f.report(
            &task,
            json!({"status":"continue","handoff":"verify this later"}),
        )
        .await
        .tasks
        .remove(0)
    };
    let store = FlockStore::open(home.path()).unwrap();
    let restored = store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(restored.loop_state, t.loop_state);
    assert!(
        store
            .claim_next_ready_tasks(now_unix_ms(), 4)
            .unwrap()
            .is_empty()
    );
    assert!(store.find_held_lock_by_task(&t.id).unwrap().is_some());
    assert_eq!(
        store
            .expire_stale_leases(t.lease_expires_at.unwrap() + 1)
            .unwrap()
            .len(),
        1
    );
    let expired = store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(expired.status, GoalTaskStatus::NeedsReview);
    assert_eq!(expired.loop_state.unwrap().completed_rounds, 0);
    assert!(store.find_held_lock_by_task(&t.id).unwrap().is_some());
}

#[tokio::test]
async fn boot_and_grace_do_not_release_a_loop_without_exit() {
    for reported in [true, false] {
        let f = Fixture::new();
        f.create(json!({"enabled":true}), None).await;
        let task = f.claim();
        let id = &task.id;
        let store = &f.state.store;
        let lock = store.find_held_lock_by_task(id).unwrap().unwrap();
        let payload = json!({"status":"continue","handoff":"check parser"});
        if reported {
            f.report(&task, payload.clone()).await;
        }
        f.create(Value::Null, None).await;
        let now = now_unix_ms();
        let reconciled = store.reconcile_running_tasks_on_boot(now).unwrap();
        assert_eq!(reconciled.len(), 1);
        let blocked = store.get_goal_task(id).unwrap().unwrap();
        assert_eq!(blocked.status, GoalTaskStatus::NeedsReview);
        assert_eq!(store.find_held_lock_by_task(id).unwrap().as_ref(), Some(&lock));
        store.release_unconfirmed_task_lock(&blocked, now + 90_000).unwrap();
        assert!(store.reconcile_running_tasks_on_boot(now + 90_001).unwrap().is_empty());
        assert!(store.claim_next_ready_tasks(now + 90_002, 4).unwrap().is_empty());
        assert!(handle_task_report(
            &f.state, &CallerIdentity::Peer(task.assignee_peer), id,
            serde_json::from_value(payload).unwrap()
        ).await.is_err());
        assert_eq!(store.get_goal_task(id).unwrap().unwrap(), blocked);

        flock_hub::goal::handle_task_turn_finished(&f.state, id, "").await;
        flock_hub::goal::handle_task_turn_finished(&f.state, id, "duplicate").await;
        let after = store.get_goal_task(id).unwrap().unwrap();
        if reported {
            assert_eq!(after.attempt, 2);
            let run = after.loop_state.unwrap();
            assert_eq!(run.completed_rounds, 1);
            assert_eq!(run.handoff.as_deref(), Some("check parser"));
            assert_eq!(store.find_held_lock_by_task(id).unwrap(), Some(lock));
        } else {
            assert_eq!(after.status, GoalTaskStatus::NeedsReview);
            assert_eq!(after.loop_state.unwrap().completed_rounds, 0);
            assert!(store.find_held_lock_by_task(id).unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn duplicate_worker_exit_cannot_unlock_an_interrupted_verifier() {
    let f = Fixture::new();
    f.create(json!({"enabled":true}), Some("echo unexpected > unexpected")).await;
    let task = f.claim();
    let detail = f.report(&task, json!({"status":"done"})).await;
    let mut run = detail.tasks[0].loop_state.clone().unwrap();
    run.phase = flock_core::GoalLoopPhase::Verifying;
    let store = &f.state.store;
    store.set_loop_phase(&detail.tasks[0], &run, now_unix_ms()).unwrap();
    store.reconcile_running_tasks_on_boot(now_unix_ms()).unwrap();
    flock_hub::goal::handle_task_turn_finished(&f.state, &task.id, "duplicate").await;
    assert!(store.find_held_lock_by_task(&task.id).unwrap().is_some());
    assert!(!f.dir.path().join("unexpected").exists());
}

#[tokio::test]
async fn continue_retains_lock_during_settlement() {
    let f = Fixture::new();
    f.create(json!({"max_rounds":3,"enabled":true,"rotation":[{"peer":"claude","role":"fix"},{"peer":"codex","role":"review"}]}),None).await;
    let first = f.claim();
    f.create(Value::Null, None).await;
    let next = f
        .report(
            &first,
            json!({"status":"continue","handoff":"check edge cases"}),
        )
        .await;
    assert_eq!(next.tasks[0].status, GoalTaskStatus::Running);
    assert_eq!(next.tasks[0].attempt, 1);
    assert_eq!(
        serde_json::to_value(&next.tasks[0]).unwrap()["loop"]["phase"],
        "settling"
    );
    assert!(
        f.state
            .store
            .find_held_lock_by_task(&first.id)
            .unwrap()
            .is_some()
    );
    assert!(
        f.state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 4)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn last_round_stops_for_review_and_releases_lock() {
    let f = Fixture::new();
    f.create(json!({"enabled":true,"max_rounds":1}), None).await;
    let task = f.claim();
    f.report(&task, json!({"status":"continue","handoff":"still open"}))
        .await;
    flock_hub::goal::handle_task_turn_finished(&f.state, &task.id, "").await;
    let task = f.state.store.get_goal_task(&task.id).unwrap().unwrap();
    assert_eq!(task.status, GoalTaskStatus::NeedsReview);
    let run = task.loop_state.unwrap();
    assert_eq!(run.completed_rounds, 1);
    assert_eq!(run.stop_reason.as_deref(), Some("budget_rounds"));
    assert!(
        f.state
            .store
            .find_held_lock_by_task(&task.id)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn missing_report_never_runs_verifier() {
    let f = Fixture::new();
    f.create(json!({"enabled":true}), Some("echo unexpected > unexpected"))
        .await;
    let task = f.claim();
    flock_hub::goal::handle_task_turn_finished(&f.state, &task.id, "finished").await;
    let updated = f.state.store.get_goal_task(&task.id).unwrap().unwrap();
    assert!(!f.dir.path().join("unexpected").exists());
    assert_eq!(updated.status, GoalTaskStatus::NeedsReview);
    assert_eq!(updated.loop_state.unwrap().completed_rounds, 0);
}

#[tokio::test]
async fn handoff_advances_in_place_and_fences_old_reports() {
    let f = Fixture::new();
    f.create(json!({"enabled":true,"rotation":[{"peer":"claude"},{"peer":"codex","model":"review-model"}],"fresh_session":false}),None).await;
    let first = f.claim();
    let lock = f
        .state
        .store
        .find_held_lock_by_task(&first.id)
        .unwrap()
        .unwrap();
    let receipt = f
        .report(
            &first,
            json!({"status":"continue","session_id":"earlier","handoff":"check edge cases"}),
        )
        .await;
    flock_hub::goal::handle_task_turn_finished(&f.state, &first.id, "").await;
    let second = f.state.store.get_goal_task(&first.id).unwrap().unwrap();
    assert_eq!(second.status, GoalTaskStatus::Running);
    assert_eq!((second.attempt, second.retry_count), (2, 0));
    assert_ne!(first.assignee_peer, second.assignee_peer);
    assert_eq!(second.model.as_deref(), Some("review-model"));
    assert_eq!(second.worker_session_id, None);
    assert_eq!(second.instruction, first.instruction);
    assert_eq!(
        second.loop_state.as_ref().unwrap().handoff.as_deref(),
        Some("check edge cases")
    );
    assert_eq!(
        f.state.store.find_held_lock_by_task(&first.id).unwrap(),
        Some(lock)
    );
    assert!(
        f.state
            .store
            .finish_loop_round(
                &receipt.tasks[0],
                second.loop_state.as_ref().unwrap(),
                None,
                None,
                now_unix_ms()
            )
            .unwrap()
            .is_none()
    );
    let caller = CallerIdentity::Peer(second.assignee_peer.clone());
    let done = || serde_json::from_value(json!({"status":"done"})).unwrap();
    assert!(
        handle_task_report(&f.state, &caller, &first.id, done())
            .await
            .is_err()
    );
    let handle = format!("{}-attempt-2", first.id);
    assert!(
        handle_task_report(&f.state, &caller, &handle, done())
            .await
            .is_ok()
    );
    flock_hub::goal::handle_task_turn_finished(&f.state, &first.id, "stale").await;
    assert_eq!(
        f.state
            .store
            .get_goal_task(&first.id)
            .unwrap()
            .unwrap()
            .status,
        GoalTaskStatus::Running
    );
}

#[tokio::test]
async fn origin_stop_file_preempts_done_and_blocks_retry_until_removed() {
    let f = Fixture::new();
    f.create(
        json!({"enabled":true,"stop_file":"STOP"}),
        Some("echo unexpected > unexpected"),
    )
    .await;
    let task = f.claim();
    f.report(&task, json!({"status":"done"})).await;
    let stop = f.dir.path().join("STOP");
    std::fs::write(&stop, "pause work\nnow").unwrap();
    flock_hub::goal::handle_task_turn_finished(&f.state, &task.id, "").await;
    let updated = f.state.store.get_goal_task(&task.id).unwrap().unwrap();
    assert_eq!(updated.status, GoalTaskStatus::NeedsReview);
    assert_eq!(
        updated.loop_state.unwrap().stop_reason.as_deref(),
        Some("stop_file")
    );
    assert!(!f.dir.path().join("unexpected").exists());
    let retry = || {
        serde_json::from_value(
            json!({"action":"retry","task_id":task.id,"text":"use narrower tests"}),
        )
        .unwrap()
    };
    assert!(
        flock_hub::goal::handle_goal_control(
            &f.state,
            &CallerIdentity::Human,
            &task.goal_id,
            retry()
        )
        .await
        .is_err()
    );
    std::fs::remove_file(stop).unwrap();
    let resumed = flock_hub::goal::handle_goal_control(
        &f.state,
        &CallerIdentity::Human,
        &task.goal_id,
        retry(),
    )
    .await
    .unwrap();
    assert_eq!(resumed.tasks[0].status, GoalTaskStatus::Pending);
    assert_eq!(
        resumed.tasks[0].loop_state.as_ref().unwrap().stop_reason,
        None
    );
}

#[tokio::test]
async fn verifier_decides_done_and_records_evidence() {
    for (code, status, reason) in [
        (0, GoalTaskStatus::Done, "verified_done"),
        (1, GoalTaskStatus::NeedsReview, "budget_rounds"),
    ] {
        let f = Fixture::new();
        let verify = if cfg!(windows) {
            format!("echo evidence 1>&2 & exit /b {code}")
        } else {
            format!("echo evidence >&2; exit {code}")
        };
        f.create(json!({"enabled":true,"max_rounds":1}), Some(&verify))
        .await;
        let task = f.claim();
        f.report(&task, json!({"status":"done","summary":"trust me"}))
            .await;
        flock_hub::goal::handle_task_turn_finished(&f.state, &task.id, "").await;
        let updated = f.state.store.get_goal_task(&task.id).unwrap().unwrap();
        assert_eq!(updated.status, status);
        assert!(updated.verify_output.unwrap().contains("evidence"));
        let run = updated.loop_state.unwrap();
        assert_eq!(run.stop_reason.as_deref(), Some(reason));
        if code != 0 {
            assert_eq!(run.fingerprints.len(), 1);
        }
    }
}

fn remote_fixture() -> Fixture {
    let f = Fixture::new();
    let mut peer = f.state.store.resolve_peer("claude").unwrap().unwrap();
    peer.endpoint = flock_core::PeerEndpoint::Remote {
        url: "http://localhost".into(),
        auth_ref: None,
        remote_hub_id: Some("worker".into()),
        remote_peer_id: None,
        remote_harness_kind: None,
    };
    f.state.store.upsert_peer(&peer).unwrap();
    f
}

#[tokio::test]
async fn projected_conflict_blocks_verification_and_stale_retry() {
    let f = remote_fixture();
    let base = "rev-0000000000000001";
    let mut rec: flock_core::WorkspaceProjectionRecord = serde_json::from_value(json!({
        "id":"project","role":"origin","origin_node_id":"origin","peer_hub_id":"worker",
        "origin_workspace":f.dir.path(),"base_revision":base,"head_revision":base,
        "status":"ready","created_at":1,"updated_at":1
    }))
    .unwrap();
    f.state.store.upsert_workspace_projection(&rec).unwrap();
    validate_and_create_goal(&f.state,&CallerIdentity::Human,serde_json::from_value(json!({
        "title":"project","description":"review","workspace_path":f.dir.path(),
        "tasks":[{"key":"work","assignee_peer":"claude","instruction":"fix","loop":{"enabled":true},
        "verify_cmd":"echo unexpected > unexpected","projection":{"projection_id":"project","base_revision":base}}]
    })).unwrap()).await.unwrap();
    let t = f.claim();
    let id = format!("{}-attempt-1-loop", t.id);
    f.state
        .store
        .record_attempt_binding(&t.id, Some(1), None, None, Some(&id))
        .unwrap();
    let callback = |packet: Value| {
        flock_hub::goal::handle_remote_task_report(
            &f.state,
            &id,
            GoalTaskStatus::Done,
            None,
            None,
            Some(packet.to_string()),
            None,
        )
    };
    callback(json!({"phase":"reported","report":{"status":"done"}}))
        .await
        .unwrap();
    callback(json!({"phase":"exited"})).await.unwrap();
    assert!(callback(json!({"phase":"finished","verification":{"exit_code":0,"timed_out":false,"output_tail":"worker","passed":true,"stderr_tail":""}})).await.is_err());
    rec.status = flock_core::ProjectionStatus::Conflict;
    f.state.store.upsert_workspace_projection(&rec).unwrap();
    callback(json!({"phase":"finished"})).await.unwrap();
    let queued = f.state.store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(
        queued.status,
        GoalTaskStatus::Running,
        "callback should only persist the receipt"
    );
    assert_eq!(
        queued.loop_state.unwrap().phase,
        flock_core::GoalLoopPhase::Verifying
    );
    assert!(
        f.state
            .store
            .find_held_lock_by_task(&t.id)
            .unwrap()
            .is_some()
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while f.state.store.get_goal_task(&t.id).unwrap().unwrap().status == GoalTaskStatus::Running
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let end = f.state.store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(end.status, GoalTaskStatus::NeedsReview);
    let run = end.loop_state.unwrap();
    assert_eq!(run.stop_reason.as_deref(), Some("projection_review"));
    assert_eq!(run.completed_rounds, 0);
    assert!(!f.dir.path().join("unexpected").exists());
    let retry = || {
        flock_hub::goal::handle_goal_control(
            &f.state,
            &CallerIdentity::Human,
            &t.goal_id,
            serde_json::from_value(json!({"action":"retry","task_id":t.id})).unwrap(),
        )
    };
    assert!(retry().await.is_err(), "unresolved projection conflict");
    rec.status = flock_core::ProjectionStatus::Applied;
    rec.head_revision = Some("rev-0000000000000002".into());
    f.state.store.upsert_workspace_projection(&rec).unwrap();
    assert!(retry().await.is_err(), "unconfirmed base after lost ACK");
}

#[tokio::test]
async fn remote_turn_failure_stops_a_reported_loop_without_spending_a_round() {
    for exited in [false, true] {
        let f = remote_fixture();
        f.create(json!({"enabled":true}), None).await;
        let task = f.claim();
        let id = format!("{}-attempt-1-loop", task.id);
        let store = &f.state.store;
        store.record_attempt_binding(&task.id, Some(1), None, None, Some(&id)).unwrap();
        let report = |packet: Value| {
            flock_hub::goal::handle_remote_task_report(
                &f.state, &id, GoalTaskStatus::Done, None, None, Some(packet.to_string()), None,
            )
        };
        report(json!({"phase":"reported","report":{"status":"done"}})).await.unwrap();
        if exited {
            report(json!({"phase":"exited"})).await.unwrap();
        }
        // A normal turn end is not a substitute for the scoped final result.
        let before = store.get_goal_task(&task.id).unwrap().unwrap();
        for error in [None, Some("  "), Some("unrelated turn notification")] {
            flock_hub::goal::handle_remote_task_turn_finished(
                &f.state, &id, None, None, error,
            ).await;
            assert_eq!(store.get_goal_task(&task.id).unwrap().unwrap(), before);
            assert!(store.find_held_lock_by_task(&task.id).unwrap().is_some());
        }
        flock_hub::goal::handle_remote_task_turn_finished(
            &f.state, &id, None, None, Some("worker workspace unavailable"),
        ).await;
        let failed = store.get_goal_task(&task.id).unwrap().unwrap();
        assert_eq!(failed.status, GoalTaskStatus::Failed);
        assert_eq!(failed.loop_state.unwrap().completed_rounds, 0);
        assert!(store.find_held_lock_by_task(&task.id).unwrap().is_none());
    }
}

#[tokio::test]
async fn remote_restart_waits_for_matching_exit_then_final_result() {
    let f = remote_fixture();
    f.create(json!({"enabled":true}), None).await;
    let task = f.claim();
    let id = format!("{}-attempt-1-loop", task.id);
    let store = &f.state.store;
    store.record_attempt_binding(&task.id, Some(1), None, None, Some(&id)).unwrap();
    let callback = |packet: Value| flock_hub::goal::handle_remote_task_report(
        &f.state, &id, GoalTaskStatus::Done, None, None, Some(packet.to_string()), None,
    );
    let report = json!({"phase":"reported","report":{"status":"done"}});
    callback(report.clone()).await.unwrap();
    store.reconcile_running_tasks_on_boot(now_unix_ms()).unwrap();
    let current = || store.get_goal_task(&task.id).unwrap().unwrap();
    let blocked = current();
    callback(report).await.unwrap();
    callback(json!({"phase":"finished"})).await.unwrap();
    assert_eq!(current(), blocked);
    callback(json!({"phase":"exited"})).await.unwrap();
    callback(json!({"phase":"exited"})).await.unwrap();
    assert_eq!(current().loop_state.unwrap().phase, flock_core::GoalLoopPhase::AwaitingWorker);
    store.reconcile_running_tasks_on_boot(now_unix_ms()).unwrap();
    flock_hub::goal::handle_remote_task_turn_finished(
        &f.state, &id, None, None, Some("duplicate turn end"),
    ).await;
    assert!(store.find_held_lock_by_task(&task.id).unwrap().is_some());
    callback(json!({"phase":"finished"})).await.unwrap();
    callback(json!({"phase":"finished"})).await.unwrap();
    assert_eq!(current().status, GoalTaskStatus::Done);
    assert_eq!(current().loop_state.unwrap().completed_rounds, 1);
    assert!(store.find_held_lock_by_task(&task.id).unwrap().is_none());
}

#[tokio::test]
async fn stale_remote_receipts_and_exits_cannot_settle_the_next_dispatch() {
    let f = remote_fixture();
    f.create(json!({"enabled":true}), None).await;
    let t = f.claim();
    let first = format!("{}-attempt-1-loop", t.id);
    let second = format!("{}-attempt-2-loop", t.id);
    f.state
        .store
        .record_attempt_binding(&t.id, Some(1), None, None, Some(&first))
        .unwrap();
    for packet in [
        json!({"phase":"reported","report":{"status":"continue","handoff":"review"}}),
        json!({"phase":"exited"}),
        json!({"phase":"finished"}),
    ] {
        flock_hub::goal::handle_remote_task_report(
            &f.state,
            &first,
            GoalTaskStatus::Continue,
            None,
            None,
            Some(packet.to_string()),
            None,
        )
        .await
        .unwrap();
    }
    let next = f
        .state
        .store
        .record_attempt_binding(&t.id, Some(2), None, None, Some(&second))
        .unwrap()
        .unwrap();
    flock_hub::goal::handle_remote_task_report(
        &f.state,
        &first,
        GoalTaskStatus::Done,
        None,
        None,
        Some(json!({"phase":"reported","report":{"status":"done"}}).to_string()),
        Some("old".into()),
    )
    .await
    .unwrap();
    flock_hub::goal::handle_remote_task_turn_finished(
        &f.state,
        &first,
        None,
        None,
        Some("late failure"),
    )
    .await;
    assert_eq!(f.state.store.get_goal_task(&t.id).unwrap().unwrap(), next);
}

#[tokio::test]
async fn remote_verification_is_authoritative_only_without_a_projection() {
    let f = remote_fixture();
    f.create(json!({"enabled":true}), Some("echo unexpected > unexpected"))
        .await;
    let t = f.claim();
    let id = format!("{}-attempt-1-loop", t.id);
    f.state
        .store
        .record_attempt_binding(&t.id, Some(1), None, None, Some(&id))
        .unwrap();
    let callback = |packet: Value| {
        flock_hub::goal::handle_remote_task_report(
            &f.state,
            &id,
            GoalTaskStatus::Done,
            None,
            None,
            Some(packet.to_string()),
            None,
        )
    };
    callback(json!({"phase":"reported","report":{"status":"done","summary":"ready"}}))
        .await
        .unwrap();
    assert_eq!(
        f.state.store.get_goal_task(&t.id).unwrap().unwrap().status,
        GoalTaskStatus::Running
    );
    callback(json!({"phase":"exited"})).await.unwrap();
    let verification = flock_hub::goal::run_verify_cmd(
        f.dir.path().to_str().unwrap(),
        if cfg!(windows) {
            "(for /L %i in (1,1,500) do @echo 0123456789) 1>&2 & echo checked 1>&2"
        } else {
            "printf '%05000d' 0 >&2; echo checked >&2"
        },
        5,
    )
    .await;
    assert!(verification.stderr_tail.ends_with("checked"));
    callback(json!({"phase":"finished","verification":verification}))
        .await
        .unwrap();
    let task = f.state.store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(task.status, GoalTaskStatus::Done);
    assert_eq!(
        task.loop_state.unwrap().stop_reason.as_deref(),
        Some("verified_done")
    );
    assert!(!f.dir.path().join("unexpected").exists());
}

#[tokio::test]
async fn peer_loop_requires_approval_even_without_a_command() {
    let f = Fixture::new();
    let peer = CallerIdentity::Peer("claude".into());
    let input = json!({"title":"approval","description":"check","workspace_path":f.dir.path(),
        "tasks":[{"key":"a","instruction":"review","assignee_peer":"codex","loop":{"enabled":true}}]});
    let detail = validate_and_create_goal(&f.state, &peer, serde_json::from_value(input).unwrap())
        .await
        .unwrap();
    assert_eq!(detail.goal.status, flock_core::GoalStatus::PendingApproval);
    assert!(
        f.state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 1)
            .unwrap()
            .is_empty()
    );
    let approve = serde_json::from_value(json!({"action":"approve"})).unwrap();
    assert!(
        flock_hub::goal::handle_goal_control(&f.state, &peer, &detail.goal.id, approve)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn expired_lease_and_answer_do_not_spend_rounds() {
    let f = Fixture::new();
    f.create(json!({"enabled":true}), None).await;
    let first = f.claim();
    f.report(
        &first,
        json!({"status":"needs_input","question":"Which path?"}),
    )
    .await;
    flock_hub::goal::handle_task_turn_finished(&f.state, &first.id, "").await;
    let (_, answer, now) = f
        .state
        .store
        .answer_needs_input_task(&first.goal_id, &first.id, "local", now_unix_ms())
        .unwrap();
    assert!(now);
    assert_eq!(answer.attempt, 2);
    let expired = f
        .state
        .store
        .expire_stale_leases(answer.lease_expires_at.unwrap() + 1)
        .unwrap();
    assert_eq!(expired.len(), 1);
    assert!(f.state.store.retry_task(&first.goal_id, &first.id, now_unix_ms()).is_err());
    flock_hub::goal::handle_task_turn_finished(
        &f.state, &format!("{}-attempt-2", first.id), ""
    ).await;
    let detail = f
        .state
        .store
        .retry_task(&first.goal_id, &first.id, now_unix_ms())
        .unwrap();
    let run = detail.tasks[0].loop_state.as_ref().unwrap();
    assert_eq!(run.completed_rounds, 0);
    assert_eq!(run.stagnant_cycles, 0);
    assert_eq!(run.deadline, first.loop_state.unwrap().deadline);
    assert_eq!(run.extra_rounds, 0);
}

#[tokio::test]
async fn failed_check_hands_off_output_then_retry_extends_budget_with_audit() {
    let mut f = Fixture::new();
    let (mut turns, _) = dispatch::install_adapters(&mut f);
    f.create(
        json!({"enabled":true,"max_rounds":2}),
        Some(if cfg!(windows) {
            "echo broken 1>&2 & exit /b 1"
        } else {
            "echo broken >&2; exit 1"
        }),
    )
    .await;
    let t = f.claim();
    f.report(&t, json!({"status":"done","handoff":"inspect test"}))
        .await;
    flock_hub::goal::handle_task_turn_finished(&f.state, &t.id, "").await;
    let next = f.state.store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(next.status, GoalTaskStatus::Running);
    assert_eq!(next.attempt, 2);
    assert!(next.verify_output.unwrap().contains("broken"));
    let handle = format!("{}-attempt-2", t.id);
    let second = tokio::time::timeout(std::time::Duration::from_secs(3), turns.recv())
        .await.unwrap().unwrap();
    handle_task_report(
        &f.state,
        &CallerIdentity::Peer(t.assignee_peer.clone()),
        &handle,
        serde_json::from_value(json!({"status":"continue","handoff":"next"})).unwrap(),
    )
    .await
    .unwrap();
    second.exit.send(("cli", "second")).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while f.state.store.get_goal_task(&t.id).unwrap().unwrap().status == GoalTaskStatus::Running {
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    assert!(
        f.state
            .store
            .retry_task(&t.goal_id, &t.id, now_unix_ms())
            .is_err()
    );
    let retry = serde_json::from_value(
        json!({"action":"retry","task_id":t.id,"text":"start with the fixture"}),
    )
    .unwrap();
    let resumed =
        flock_hub::goal::handle_goal_control(&f.state, &CallerIdentity::Human, &t.goal_id, retry)
            .await
            .unwrap();
    let run = resumed.tasks[0].loop_state.as_ref().unwrap();
    assert_eq!(
        (
            run.completed_rounds,
            run.round_limit(),
            run.trajectory.len()
        ),
        (2, 4, 2)
    );
    assert!(run.deadline > t.loop_state.unwrap().deadline);
    assert!(run.fingerprints.is_empty());
    assert_eq!(run.guidance.as_deref(), Some("start with the fixture"));
    assert!(
        resumed
            .recent_events
            .iter()
            .any(|e| e.kind == "loop_extended")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn symlink_substitution_is_rejected_before_verification() {
    let f = Fixture::new();
    f.create(
        json!({"enabled":true,"stop_file":"flags/stop"}),
        Some("echo unexpected > unexpected"),
    )
    .await;
    let t = f.claim();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), f.dir.path().join("flags")).unwrap();
    f.report(&t, json!({"status":"done"})).await;
    flock_hub::goal::handle_task_turn_finished(&f.state, &t.id, "").await;
    assert!(!f.dir.path().join("unexpected").exists());
    let current = f.state.store.get_goal_task(&t.id).unwrap().unwrap();
    assert_eq!(
        current.loop_state.unwrap().stop_reason.as_deref(),
        Some("unsafe_stop_file")
    );
}

#[tokio::test]
async fn watchdog_stops_without_dispatching_on_duration_or_unconfirmed_shutdown() {
    for cause in ["budget_duration", "shutdown_unconfirmed"] {
        let f = Fixture::new();
        f.create(json!({"enabled":true}), None).await;
        let task = f.claim();
        let reported = f
            .report(&task, json!({"status":"continue","handoff":"next"}))
            .await;
        let task = &reported.tasks[0];
        let mut r = task.loop_state.clone().unwrap();
        if cause == "budget_duration" {
            r.deadline = Some(now_unix_ms() - 1)
        } else {
            r.reported_at = Some(now_unix_ms() - 20_000)
        }
        f.state
            .store
            .set_loop_phase(task, &r, now_unix_ms())
            .unwrap();
        flock_hub::goal::spawn_goal_worker(f.state.clone());
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let next = f.state.store.get_goal_task(&task.id).unwrap().unwrap();
                if next.status == GoalTaskStatus::NeedsReview {
                    assert_eq!(next.attempt, 1);
                    assert_eq!(next.loop_state.unwrap().stop_reason.as_deref(), Some(cause));
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}
