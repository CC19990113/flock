//! T05/T10 use the real queue and store. Only the native CLI is replaced.
//! The one-shot reply lets the test choose which publication wins the race.
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, RunState,
    SendMessageRequest, SessionFilter, SessionRef, SessionStrategy, TargetRoute, TokenUsage,
    now_unix_secs,
};
use flock_hub::{
    HubState,
    queue::{run_queue_tick, validate_and_enqueue},
};
use flock_store::FlockStore;
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

const ROOM: &str = "joint-return";
const AUTHOR: &str = "claude";
const SID: &str = "claude-current";
const OTHER: &str = "reviewer";
const HUMAN: &str = "human";
const FINAL: &str = "收到";
const LIMIT: Duration = Duration::from_secs(10);

struct Turn {
    input: AdapterDispatchRequest,
    finish: oneshot::Sender<()>,
}

struct Cli(mpsc::UnboundedSender<Turn>);

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Cli {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Claude
    }
    fn capabilities(&self) -> AdapterCapabilities {
        AdapterCapabilities::default()
    }
    async fn is_online(&self, _: &PeerProfile) -> bool {
        true
    }
    async fn list_sessions(&self, _: &PeerProfile, _: &SessionFilter) -> Result<Vec<SessionRef>> {
        Ok(vec![])
    }
    async fn refresh_session_states(
        &self,
        _: &PeerProfile,
        _: &[String],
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
    async fn is_session_idle(&self, _: &PeerProfile, _: &str) -> Result<bool> {
        Ok(true)
    }
    async fn dispatch(&self, input: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let actual_session_id = if input.is_new_session {
            "fresh".into()
        } else {
            input.session_key.clone()
        };
        let (finish, wait) = oneshot::channel();
        self.0.send(Turn { input, finish }).unwrap();
        timeout(LIMIT, wait).await.unwrap().unwrap();
        Ok(AdapterDispatchOutcome {
            actual_session_id,
            delivered: true,
            channel: "cli".into(),
            defer_reason: None,
            direct_reply: Some(FINAL.into()),
            token_usage: Some(usage()),
        })
    }
}

fn usage() -> TokenUsage {
    TokenUsage {
        input_tokens: 11,
        output_tokens: 2,
        total_tokens: 13,
        ..Default::default()
    }
}

fn existing(id: &str) -> SessionStrategy {
    SessionStrategy::Existing {
        session_id: id.into(),
        fallback_to_new: false,
    }
}

struct Hub {
    state: Arc<HubState>,
    starts: mpsc::UnboundedReceiver<Turn>,
}

impl Hub {
    fn new() -> Self {
        Self::from_store(FlockStore::open_in_memory().unwrap())
    }

    fn from_store(store: FlockStore) -> Self {
        let (tx, starts) = mpsc::unbounded_channel();
        let mut state = HubState::new(store);
        let cli = Arc::new(Cli(tx));
        Arc::get_mut(&mut state)
            .unwrap()
            .runtime_adapters
            .insert(cli.kind(), cli.clone());
        for (id, session) in [(AUTHOR, SID), (OTHER, "review-1")] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind: cli.kind(),
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        max_retries: 0,
                        dispatch_preference: DispatchPreference::CliOnly,
                        ..Default::default()
                    },
                })
                .unwrap();
            state
                .store
                .upsert_session(&SessionRef {
                    peer_id: id.into(),
                    session_id: session.into(),
                    run_state: RunState::Idle,
                    updated_at: now_unix_secs(),
                    title: None,
                    workspace_path: None,
                    summary: None,
                    stalled: false,
                    busy_since: None,
                })
                .unwrap();
        }
        state.store.ensure_room(Some(ROOM), None).unwrap();
        state
            .store
            .set_room_members(ROOM, &[AUTHOR.into(), OTHER.into()])
            .unwrap();
        Self { state, starts }
    }

    async fn send(
        &self,
        target: &str,
        session_strategy: SessionStrategy,
        text: &str,
        parent: Option<&str>,
    ) -> DeliveryRecord {
        let human = target == AUTHOR;
        let req = SendMessageRequest {
            room_id: Some(ROOM.into()),
            room_title: None,
            from_peer: Some(if human { HUMAN } else { AUTHOR }.into()),
            from_session: (!human).then(|| SID.into()),
            targets: vec![TargetRoute {
                peer_id: target.into(),
                session_strategy,
                model: None,
            }],
            content: text.into(),
            reply_to: parent.map(str::to_owned),
            attachments: None,
        };
        let mut sent = validate_and_enqueue(&self.state, req).await.unwrap();
        assert_eq!(sent.deliveries.len(), 1);
        let d = sent.deliveries.remove(0);
        assert_eq!(d.target_peer, target);
        assert_eq!(d.message_id, sent.message_id);
        if target == HUMAN {
            assert_eq!(d.status, DeliveryStatus::Delivered);
        }
        d
    }

    async fn start(&mut self, d: &DeliveryRecord) -> Turn {
        run_queue_tick(&self.state).await.unwrap();
        let turn = timeout(LIMIT, self.starts.recv()).await.unwrap().unwrap();
        assert_eq!(turn.input.peer.id, AUTHOR);
        assert_eq!(turn.input.room_id, ROOM);
        assert_eq!(turn.input.messages.len(), 1);
        assert_eq!(turn.input.messages[0].id, d.message_id);
        turn
    }

    async fn finish(&mut self, d: &DeliveryRecord, turn: Turn, sid: &str) -> ChatMessage {
        turn.finish.send(()).unwrap();
        let done = timeout(LIMIT, async {
            loop {
                let row = self.state.store.get_delivery(&d.id).unwrap().unwrap();
                if row.status.is_terminal() {
                    break row;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(done.status, DeliveryStatus::Delivered, "{done:?}");
        assert_eq!(done.target_session.as_deref(), Some(sid));
        assert_eq!(done.attempts, 1);
        assert!(
            self.starts.try_recv().is_err(),
            "unexpected second dispatch"
        );
        self.final_for(&d.message_id, sid)
    }

    fn final_for(&self, parent: &str, session: &str) -> ChatMessage {
        let history = self.state.store.list_room_messages(ROOM, 32).unwrap();
        let finals: Vec<_> = history
            .iter()
            .filter(|m| {
                m.from_peer == AUTHOR && m.content == FINAL && m.reply_to.as_deref() == Some(parent)
            })
            .collect();
        assert_eq!(finals.len(), 1, "final for {parent} in {history:?}");
        assert_eq!(finals[0].from_session.as_deref(), Some(session));
        assert_eq!(finals[0].token_usage, Some(usage()));
        finals[0].clone()
    }

    fn assert_human_receipt(&self, d: &DeliveryRecord) {
        let rows = self.state.store.list_deliveries(None, 32).unwrap();
        let receipts: Vec<_> = rows
            .iter()
            .filter(|row| row.message_id == d.message_id)
            .collect();
        assert_eq!(receipts, [d]);
        assert_eq!(d.target_peer, HUMAN);
        assert_eq!(d.status, DeliveryStatus::Delivered);
    }
}

#[tokio::test]
async fn t05_new_with_cwd_overrides_resumable_parent() {
    let mut h = Hub::new();
    let parent = h
        .send(HUMAN, SessionStrategy::Auto, "old thread", None)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let strategy = SessionStrategy::New {
        title: None,
        cwd: Some(dir.path().to_str().unwrap().into()),
    };
    let d = h
        .send(
            AUTHOR,
            strategy.clone(),
            "work here",
            Some(&parent.message_id),
        )
        .await;
    assert_eq!(d.session_strategy, strategy);
    assert_eq!(d.target_session, None);
    let turn = h.start(&d).await;
    assert!(turn.input.is_new_session);
    assert_eq!(turn.input.strategy, strategy);
    assert_eq!(turn.input.messages[0].reply_to, Some(parent.message_id));
    h.finish(&d, turn, "fresh").await;
}

#[tokio::test]
async fn t05_auto_still_resumes_the_exact_parent() {
    let mut h = Hub::new();
    let parent = h
        .send(HUMAN, SessionStrategy::Auto, "old thread", None)
        .await;
    let d = h
        .send(
            AUTHOR,
            SessionStrategy::Auto,
            "continue",
            Some(&parent.message_id),
        )
        .await;
    assert_eq!(d.target_session.as_deref(), Some(SID));
    let turn = h.start(&d).await;
    assert!(!turn.input.is_new_session);
    assert_eq!(turn.input.session_key, SID);
    h.finish(&d, turn, SID).await;
}

async fn intermediate(target: &str, text: &str, linked: bool) {
    let mut h = Hub::new();
    let d = h.send(AUTHOR, existing(SID), "summarize", None).await;
    let turn = h.start(&d).await;
    let parent = linked.then_some(d.message_id.as_str());
    let strategy = if target == HUMAN {
        SessionStrategy::Auto
    } else {
        existing("review-1")
    };
    let mid = h.send(target, strategy, text, parent).await;
    let answer = h.finish(&d, turn, SID).await;
    assert_ne!(answer.id, mid.message_id);
    let saved = h.state.store.get_message(&mid.message_id).unwrap().unwrap();
    assert_eq!(saved.content, text);
    assert_eq!(saved.reply_to.as_deref(), parent);
    assert_eq!(saved.from_session.as_deref(), Some(SID));
    assert!(saved.token_usage.is_none());
}

#[tokio::test]
async fn t10_progress_to_human_preserves_native_answer() {
    intermediate(HUMAN, "halfway through the review", true).await;
}

#[tokio::test]
async fn t10_question_to_peer_preserves_native_answer() {
    intermediate(OTHER, "can you review?", true).await;
}

#[tokio::test]
async fn t10_unlinked_post_preserves_native_answer() {
    intermediate(HUMAN, "unrelated announcement", false).await;
}

#[tokio::test]
async fn t10_explicit_first_deduplicates_only_within_each_request() {
    let mut h = Hub::new();
    let mut answers = Vec::new();
    for task in ["inspect A", "inspect B"] {
        let d = h.send(AUTHOR, existing(SID), task, None).await;
        let turn = h.start(&d).await;
        let explicit = h
            .send(HUMAN, SessionStrategy::Auto, FINAL, Some(&d.message_id))
            .await;
        let answer = h.finish(&d, turn, SID).await;
        assert_eq!(answer.id, explicit.message_id);
        h.assert_human_receipt(&explicit);
        answers.push(answer);
    }
    assert_ne!(answers[0].reply_to, answers[1].reply_to);
    assert_ne!(answers[0].id, answers[1].id);
}

#[tokio::test]
async fn t10_native_first_late_explicit_returns_the_same_result() {
    let mut h = Hub::new();
    let d = h.send(AUTHOR, existing(SID), "inspect", None).await;
    let turn = h.start(&d).await;
    let native = h.finish(&d, turn, SID).await;
    let explicit = h
        .send(HUMAN, SessionStrategy::Auto, FINAL, Some(&d.message_id))
        .await;
    assert_eq!(explicit.message_id, native.id);
    assert_eq!(h.final_for(&d.message_id, SID), native);
    h.assert_human_receipt(&explicit);
}

#[tokio::test]
async fn t10_native_insert_failure_reopens_and_publishes_without_rerunning_adapter() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let mut hub = Hub::from_store(store);
    let db = flock_store::database::status(dir.path())
        .unwrap()
        .location
        .path;
    let db = rusqlite::Connection::open(db).unwrap();
    let d = hub.send(AUTHOR, existing(SID), "commit once", None).await;
    let turn = hub.start(&d).await;
    db.execute_batch(
        "CREATE TRIGGER fail_native BEFORE INSERT ON messages
        WHEN NEW.from_peer='claude' BEGIN SELECT RAISE(ABORT,'injected result failure'); END;",
    )
    .unwrap();
    turn.finish.send(()).unwrap();
    timeout(LIMIT, async {
        loop {
            let row = hub.state.store.get_delivery(&d.id).unwrap().unwrap();
            if row.status == DeliveryStatus::Delivered {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        hub.state.store.list_room_messages(ROOM, 10).unwrap().len(),
        1
    );
    assert_eq!(
        hub.state
            .store
            .pending_room_replies(i64::MAX)
            .unwrap()
            .len(),
        1
    );
    assert!(hub.starts.try_recv().is_err());
    db.execute_batch("DROP TRIGGER fail_native;").unwrap();
    drop(db);
    drop(hub);
    let mut reopened = Hub::from_store(FlockStore::open(dir.path()).unwrap());
    reopened.state.store.recover_deliveries_on_boot().unwrap();
    let (a, b) = tokio::join!(
        run_queue_tick(&reopened.state),
        run_queue_tick(&reopened.state)
    );
    a.unwrap();
    b.unwrap();
    run_queue_tick(&reopened.state).await.unwrap();
    assert!(
        reopened
            .state
            .store
            .pending_room_replies(i64::MAX)
            .unwrap()
            .is_empty()
    );
    let answer = reopened.final_for(&d.message_id, SID);
    let receipts = reopened
        .state
        .store
        .list_deliveries_for_message(&answer.id)
        .unwrap();
    assert_eq!(receipts.len(), 1);
    reopened.assert_human_receipt(&receipts[0]);
    assert_eq!(
        reopened
            .state
            .store
            .get_delivery(&d.id)
            .unwrap()
            .unwrap()
            .attempts,
        1
    );
    assert!(reopened.starts.try_recv().is_err());
}
