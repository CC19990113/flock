//! Ephemeral loopback Hub with real queue, SQLite and human/peer routes.
//! Only the harness is controlled, at the same boundary used by CLI adapters.
use super::mcp;
use flock_core::{
    AdapterCapabilities, AdapterDispatchOutcome, AdapterDispatchRequest, AdapterRoutingContext,
    ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, FlockError, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, Result, SessionFilter,
    SessionRef,
};
use flock_hub::{HubState, build_router, queue::run_queue_tick};
use flock_store::FlockStore;
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    process::Command,
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

pub const LIMIT: Duration = Duration::from_secs(15);
const PEERS: [(&str, HarnessKind); 4] = [
    ("claude", HarnessKind::Claude),
    ("codex", HarnessKind::ChatGpt),
    ("pi", HarnessKind::Pi),
    ("dsh", HarnessKind::DshDesktop),
];

pub fn seed(path: &Path) {
    let home = path.join("rooms.db");
    fs::create_dir(&home).unwrap();
    let store = FlockStore::open(&home).unwrap();
    // Keep the simulated peer 'codex' unambiguous alongside built-in aliases.
    store.delete_peer("chatgpt").unwrap();
    for (id, kind) in PEERS {
        store
            .upsert_peer(&PeerProfile {
                id: id.into(),
                display_name: id.into(),
                aliases: vec![],
                harness_kind: kind,
                capabilities: vec![],
                description: String::new(),
                endpoint: PeerEndpoint::Local,
                permissions: PeerPermissions {
                    dispatch_preference: DispatchPreference::CliOnly,
                    debounce_ms: 0,
                    max_retries: 0,
                    max_autonomous_hops: 6,
                    ..Default::default()
                },
            })
            .unwrap();
    }
    for room in ["R", "S"] {
        let project = path.join(format!("project-{room}"));
        fs::create_dir(&project).unwrap();
        fs::write(project.join("project.txt"), room).unwrap();
        store.ensure_room(Some(room), None).unwrap();
        store
            .set_room_members(room, &PEERS.map(|(id, _)| id.to_string()))
            .unwrap();
        store
            .set_room_workspace(room, project.to_str(), None)
            .unwrap();
        store.set_room_ai_handoff_enabled(room, true).unwrap();
        let sessions = if room == "R" {
            vec![("claude", "Claude-R"), ("codex", "C1"), ("codex", "C2")]
        } else {
            vec![("claude", "Claude-S")]
        };
        for (peer, session) in sessions {
            store.upsert_session(&serde_json::from_value(json!({
                "peer_id":peer,"session_id":session,"workspace_path":project,"run_state":"idle"
            })).unwrap()).unwrap();
        }
    }
}

pub struct Turn {
    pub req: AdapterDispatchRequest,
    pub row: DeliveryRecord,
    pub project: String,
    reply: oneshot::Sender<Result<String>>,
}
struct Runtime {
    kind: HarnessKind,
    store: FlockStore,
    starts: mpsc::UnboundedSender<Turn>,
}

#[async_trait::async_trait]
impl HarnessRuntimeAdapter for Runtime {
    fn kind(&self) -> HarnessKind {
        self.kind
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
        peer: &PeerProfile,
        _: &SessionFilter,
    ) -> Result<Vec<SessionRef>> {
        self.store.list_sessions(Some(&peer.id))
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
    async fn can_resume_session(&self, peer: &PeerProfile, id: &str) -> bool {
        self.store.get_session(&peer.id, id).unwrap().is_some()
    }
    async fn dispatch(&self, req: AdapterDispatchRequest) -> Result<AdapterDispatchOutcome> {
        let session = req.session_key.clone();
        let project = self
            .store
            .get_session(&req.peer.id, &session)?
            .and_then(|s| s.workspace_path)
            .ok_or_else(|| FlockError::Internal(format!("unexpected session: {session}")))?;
        let row = self
            .store
            .list_deliveries_for_message(&req.messages[0].id)?
            .into_iter()
            .find(|row| row.target_peer == req.peer.id)
            .unwrap();
        let (reply, done) = oneshot::channel();
        self.starts
            .send(Turn {
                req,
                row,
                project,
                reply,
            })
            .unwrap();
        Ok(AdapterDispatchOutcome {
            actual_session_id: session,
            channel: "cli".into(),
            delivered: true,
            direct_reply: Some(
                done.await
                    .map_err(|_| FlockError::Internal("test cancelled".into()))??,
            ),
            defer_reason: None,
            token_usage: None,
        })
    }
}

pub struct Hub {
    pub state: Arc<HubState>,
    pub desktop: bool,
    base: String,
    client: Client,
    server: JoinHandle<()>,
    starts: mpsc::UnboundedReceiver<Turn>,
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}
impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn response(request: RequestBuilder) -> Value {
    let resp = request.send().await.unwrap();
    let code = resp.status();
    let text = resp.text().await.unwrap();
    assert!(code.is_success(), "{code}: {text}");
    serde_json::from_str(&text).unwrap()
}

pub fn field<'a>(v: &'a Value, name: &str) -> &'a str {
    v[name]
        .as_str()
        .unwrap_or_else(|| panic!("missing {name}: {v}"))
}

impl Hub {
    pub async fn start(path: &Path) -> Self {
        let store = FlockStore::open(&path.join("rooms.db")).unwrap();
        store.recover_deliveries_on_boot().unwrap();
        let admin = Uuid::new_v4().to_string();
        let mut state =
            HubState::with_tokens(store, Some(Uuid::new_v4().to_string()), Some(admin.clone()));
        let (tx, starts) = mpsc::unbounded_channel();
        let hub = Arc::get_mut(&mut state).unwrap();
        hub.runtime_adapters.clear();
        for (_, kind) in PEERS {
            hub.runtime_adapters.insert(
                kind,
                Arc::new(Runtime {
                    kind,
                    store: hub.store.clone(),
                    starts: tx.clone(),
                }),
            );
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (ws, _) = connect_async(format!("ws://{addr}/ws/ui?token={admin}"))
            .await
            .unwrap();
        let mut hub = Self {
            state,
            client: Client::builder().no_proxy().timeout(LIMIT).build().unwrap(),
            base: format!("http://{addr}"),
            desktop: std::env::var("FLOCK_TEST_DESKTOP").as_deref() == Ok("1"),
            server,
            starts,
            ws,
        };
        hub.frame("snapshot", None).await;
        hub
    }

    pub async fn close(mut self) {
        self.ws.close(None).await.unwrap();
        self.server.abort();
        let _ = (&mut self.server).await;
    }

    async fn frame(&mut self, kind: &str, id: Option<&str>) -> Value {
        timeout(LIMIT, async {
            loop {
                let frame = self.ws.next().await.unwrap().unwrap();
                if !frame.is_text() {
                    continue;
                }
                let event: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if event["type"] == kind && id.is_none_or(|id| event["payload"]["id"] == id) {
                    return event["payload"].clone();
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing WS frame {kind}/{id:?}"))
    }

    pub async fn check_message(&mut self, room: &str, id: &str) -> Value {
        let frame = self.frame("message_created", Some(id)).await;
        let history = self
            .get(&format!("rooms/{room}/messages?message_id={id}"))
            .await;
        let messages = history["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{history}");
        let row = &messages[0];
        for key in [
            "id",
            "room_id",
            "channel_id",
            "from_peer",
            "from_session",
            "content",
            "reply_to",
            "request_id",
            "root_request_id",
            "purpose",
            "parent_turn_id",
            "turn_id",
            "return_peer",
            "return_session",
        ] {
            assert_eq!(frame[key], row[key], "WS/history mismatch: {key}");
        }
        assert_eq!(row["room_id"], room);
        assert_eq!(row["id"], id);
        assert!(row["request_id"].is_string(), "{row}");
        for prefix in ["request", "root_request"] {
            let status = format!("{prefix}_status");
            let rev = format!("{status}_rev");
            let live = frame[&rev].as_u64().expect("WS outcome revision");
            let current = row[&rev].as_u64().expect("HTTP outcome revision");
            assert!(live <= current);
            assert!(frame[&status].is_string() && row[&status].is_string());
            if live == current {
                assert_eq!(frame[&status], row[&status]);
            }
        }
        row.clone()
    }

    pub async fn get(&self, path: &str) -> Value {
        response(
            self.client
                .get(format!("{}/api/v1/{path}", self.base))
                .bearer_auth(self.state.admin_token.as_ref().unwrap()),
        )
        .await
    }
    pub async fn post(&self, path: &str, body: &Value) -> Value {
        response(
            self.client
                .post(format!("{}/api/v1/{path}", self.base))
                .bearer_auth(self.state.admin_token.as_ref().unwrap())
                .json(body),
        )
        .await
    }
    pub async fn tool(&self, name: &str, body: Value) -> Value {
        mcp::tool(
            &self.client,
            &self.base,
            self.state.auth_token.as_ref().unwrap(),
            Some("claude"),
            name,
            body,
        )
        .await
        .unwrap()
    }
    pub async fn observe(&self, room: &str, channel: &str, session: &str) -> Value {
        let url = format!(
            "{}/api/v1/rooms/{room}/wait?channel_id={channel}&exclude_peer=codex&timeout_secs=1{session}",
            self.base
        );
        let req = self
            .client
            .get(url)
            .bearer_auth(self.state.auth_token.as_ref().unwrap())
            .header("x-flock-peer", "codex");
        let page = response(req).await;
        assert!(
            page["messages"]
                .as_array()
                .unwrap()
                .iter()
                .all(|m| m["claimed_now"] == false),
            "{page}"
        );
        page
    }

    pub async fn human(&self, room: &str, content: &str, mut body: Value) -> Value {
        let path = format!("rooms/{room}/human-message");
        body["op_id"] = json!(Uuid::new_v4().to_string());
        body["content"] = json!(content);
        body["channel_id"] = json!("main");
        let preview = self.post(&format!("{path}/preview"), &body).await;
        assert_eq!(
            preview["targets"].as_array().unwrap().len(),
            body["targets"].as_array().unwrap().len()
        );
        for route in preview["targets"].as_array().unwrap() {
            let id = field(route, "peer_id");
            assert!(body["targets"].as_array().unwrap().contains(&json!(id)));
            assert_eq!(field(&preview["workspaces"], id), self.cwd(room));
        }
        body["preview_fingerprint"] = preview["fingerprint"].clone();
        let result = self.post(&path, &body).await;
        let retry = self.post(&path, &body).await;
        assert_eq!(retry["message_id"], result["message_id"]);
        assert_eq!(retry["deliveries"], result["deliveries"]);
        result
    }

    pub fn cwd(&self, room: &str) -> String {
        self.state
            .store
            .get_room(room)
            .unwrap()
            .unwrap()
            .default_cwd
            .unwrap()
    }
    pub fn message(&self, room: &str, text: &str) -> ChatMessage {
        let all = self.state.store.list_room_messages(room, 100).unwrap();
        let matches: Vec<_> = all.iter().filter(|m| m.content == text).collect();
        assert_eq!(matches.len(), 1, "expected {text} exactly once: {all:?}");
        matches[0].clone()
    }
    pub fn deliveries(&self, id: &str) -> Vec<DeliveryRecord> {
        self.state.store.list_deliveries_for_message(id).unwrap()
    }

    pub async fn tick(&self) {
        timeout(LIMIT, run_queue_tick(&self.state))
            .await
            .unwrap()
            .unwrap();
    }
    pub async fn next(&mut self) -> Turn {
        let call = timeout(LIMIT, async {
            loop {
                self.tick().await;
                tokio::select! {
                    Some(turn)=self.starts.recv()=>return turn,
                    _=self.state.queue_notify.notified()=>{},
                    _=tokio::time::sleep(Duration::from_millis(15))=>{},
                }
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "adapter did not start: {:?}",
                self.state.store.list_pending_deliveries()
            )
        });
        let req = &call.req;
        assert_eq!(req.messages.len(), 1, "mixed batch: {req:?}");
        assert!(!req.is_new_session);
        assert_eq!(call.project, self.cwd(&req.room_id));
        if let Some(cwd) = &req.caller_workspace {
            assert_eq!(cwd, &call.project)
        }
        assert_eq!(
            fs::read_to_string(Path::new(&call.project).join("project.txt")).unwrap(),
            req.room_id
        );
        assert_eq!(call.row.target_session.as_ref(), Some(&req.session_key));
        assert_eq!(call.row.status, DeliveryStatus::Dispatched);
        assert_eq!(call.row.attempts, 1);
        call
    }
    pub async fn finish(&self, turn: Turn, reply: Result<&str>) -> DeliveryRecord {
        let expected = if reply.is_err() {
            DeliveryStatus::Failed
        } else {
            DeliveryStatus::Delivered
        };
        turn.reply.send(reply.map(str::to_owned)).unwrap();
        let row = timeout(LIMIT, async {
            loop {
                let row = self
                    .state
                    .store
                    .get_delivery(&turn.row.id)
                    .unwrap()
                    .unwrap();
                if row.status.is_terminal() {
                    return row;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("adapter did not finish");
        assert_eq!(row.status, expected, "{row:?}");
        row
    }
    pub async fn idle(&mut self) {
        self.tick().await;
        assert!(
            self.state
                .store
                .list_pending_deliveries()
                .unwrap()
                .is_empty()
        );
        assert!(self.starts.try_recv().is_err());
    }

    pub fn ui(
        &self,
        phase: &str,
        extra: &[(&str, &str)],
    ) -> impl std::future::Future<Output = ()> + use<> {
        let phase = phase.to_owned();
        let mut cmd = Command::new("node");
        cmd.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/flock-desktop"))
            .args([
                "node_modules/vitest/vitest.mjs",
                "run",
                "--config",
                "vitest.config.ts",
                "tests/ui/02/roomChannels.test.tsx",
                "-t",
                &phase,
                "--reporter=json",
            ])
            .env("FLOCK_TEST_HUB_URL", &self.base)
            .env("FLOCK_TEST_ROOM_ID", "R")
            .env(
                "FLOCK_TEST_HUB_TOKEN",
                self.state.admin_token.as_ref().unwrap(),
            )
            .env("FLOCK_TEST_PEER", "claude")
            .env("FLOCK_TEST_SESSION", "Claude-R")
            .env("FLOCK_TEST_CWD", self.cwd("R"))
            .envs(extra.iter().copied())
            .kill_on_drop(true);
        async move {
            let result = timeout(Duration::from_secs(90), cmd.output())
                .await
                .expect("Vitest timeout")
                .unwrap();
            let out = String::from_utf8_lossy(&result.stdout);
            let err = String::from_utf8_lossy(&result.stderr);
            let report: Value = serde_json::from_str(&out)
                .unwrap_or_else(|_| panic!("Vitest {phase} ({}): {out}\n{err}", result.status));
            if !result.status.success() {
                let cases = &report["testResults"][0]["assertionResults"];
                let error = cases
                    .as_array()
                    .and_then(|list| list.iter().find(|r| r["status"] == "failed"))
                    .and_then(|r| r["failureMessages"][0].as_str())
                    .unwrap_or(&out);
                panic!("{phase} Vitest failed: {error}\n{err}");
            }
            assert_eq!(
                report["numPassedTests"], 1,
                "expected exactly one {phase} case: {out}"
            );
            println!("{phase}: 1 real Desktop component case passed");
        }
    }
}
