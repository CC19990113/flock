//! Offline adapter regressions. Only the native executable / desktop is simulated.
#![cfg(feature = "bundled-adapters")]

use flock_adapter_claude::{ClaudeLayout, ClaudeRuntimeAdapter};
use flock_adapter_codebuddy::{CodeBuddyLayout, CodeBuddyRuntimeAdapter, CodeBuddyVariant};
use flock_adapter_codex::{CodexLayout, CodexRuntimeAdapter, CodexTransportMode};
use flock_adapter_grok::{GrokLayout, GrokRuntimeAdapter};
use flock_adapter_kimi::{KimiLayout, KimiRuntimeAdapter};
use flock_adapter_pi::{PiLayout, PiRuntimeAdapter};
use flock_adapter_qoder::{QoderLayout, QoderRuntimeAdapter};
use flock_adapter_zcode::{ZCodeLayout, ZCodeRuntimeAdapter};
use flock_core::{
    Attachment, ChatMessage, DeliveryRecord, DeliveryStatus, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, PeerEndpoint, PeerPermissions, PeerProfile, RunState,
    SendMessageRequest, SendMessageResponse, SessionStrategy, TargetRoute, WsAdapterMessage,
    WsUiEvent,
};
use flock_hub::queue::{run_queue_tick, validate_and_enqueue};
use flock_hub::{
    HubState,
    ws::{ws_adapter_handler, ws_ui_handler},
};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt, poll};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path, sync::Arc, task::Poll, time::Duration};
use tokio::time::{sleep, timeout};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const ROOM: &str = "adapter-room";
const SOURCE: &str = "author";
const ORIGIN: &str = "author-window";
const SID: &str = "native-window";
const BODY: &str = "review the draft";
const FINAL: &str = "review finished";
const LIMIT: Duration = Duration::from_secs(10);

// The shell captures only the prompt argument. The hold file keeps the CLI alive
// across the routing check. No system CLI lookup or interactive client is needed.
fn install_cli(root: &Path, peer: &str, state: &HubState) -> Arc<dyn HarnessRuntimeAdapter> {
    #[cfg(unix)]
    let bin = root.join(peer);
    #[cfg(windows)]
    let bin = root.join(format!("{peer}.exe"));
    let output = match peer {
        "chatgpt" => json!({"type":"item.completed","thread_id":SID,
            "item":{"type":"agent_message","id":"item","text":FINAL}}),
        "kimi" => json!({"role":"assistant","content":FINAL,"session_id":SID}),
        "pi" => json!({"type":"message_end","session_id":SID,
            "message":{"role":"assistant","content":[{"type":"text","text":FINAL}]}}),
        "zcode" => json!({"type":"turn.completed","sessionId":SID,"payload":{"response":FINAL}}),
        _ => json!({"type":"result","subtype":"success","session_id":SID,"result":FINAL}),
    };
    let init = json!({"type":"system","subtype":"init","session_id":SID});
    #[cfg(unix)]
    {
        let script = format!(
            r#"#!/bin/sh
set -eu
if [ "$1" = "--help" ]; then
    echo 'Usage: --cli -p --print --output-format'
    exit 0
fi
root=${{0%/*}}
pwd > "$root/cwd"
for arg in "$@"; do
    case "$arg" in
        *'{BODY}'*) printf '%s\n' "$arg" >> "$root/prompt" ;;
    esac
done
if [ -e "$root/hold" ]; then
    printf '%s\n' '{init}' '{init}'
    while [ -e "$root/hold" ]; do /bin/sleep 0.02; done
fi
if [ -e "$root/fail" ]; then
    echo 'controlled adapter failure' >&2
    exit 7
fi
printf '%s\n' '{output}'
"#
        );
        fs::write(&bin, script).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    {
        // A .cmd shim corrupts multiline prompts and quoted arguments. Compile
        // a tiny native process once, then copy it beside each test fixture.
        static HELPER: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
        let helper = HELPER.get_or_init(|| {
            let build = tempfile::tempdir().unwrap();
            let status = std::process::Command::new("rustc")
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/adapter_cli.rs"
                ))
                .arg("-o")
                .arg(build.path().join("mock.exe"))
                .status()
                .unwrap();
            assert!(status.success(), "failed to build native test fixture");
            fs::read(build.path().join("mock.exe")).unwrap()
        });
        fs::write(&bin, helper).unwrap();
        fs::write(root.join("init"), init.to_string()).unwrap();
        fs::write(root.join("result"), output.to_string()).unwrap();
    }

    macro_rules! cli {
        ($runtime:expr, $layout:expr) => {
            Arc::new(
                $runtime
                    .with_layout($layout)
                    .with_binary_override(Some(bin), false)
                    .with_store(state.store.clone())
                    .with_ui_tx(state.ui_tx.clone())
                    .with_queue_notify(state.queue_notify.clone())
                    .with_cli_timeout(LIMIT),
            )
        };
    }
    match peer {
        "chatgpt" => cli!(
            CodexRuntimeAdapter::new().with_transport_mode(CodexTransportMode::ExecOnly),
            CodexLayout::from_roots(root, root)
        ),
        "claude" => cli!(
            ClaudeRuntimeAdapter::new(),
            ClaudeLayout::from_roots(root, root)
        ),
        "grok" => cli!(
            GrokRuntimeAdapter::new(),
            GrokLayout::from_roots(root, root)
        ),
        "zcode" => cli!(
            ZCodeRuntimeAdapter::new(),
            ZCodeLayout::from_roots(root, root)
        ),
        "qoder" => cli!(
            QoderRuntimeAdapter::new(),
            QoderLayout::from_roots(root, root)
        ),
        "codebuddy_cn" => cli!(
            CodeBuddyRuntimeAdapter::new(CodeBuddyVariant::Cn),
            CodeBuddyLayout::from_roots(root, root, root)
        ),
        "kimi" => cli!(
            KimiRuntimeAdapter::new(),
            KimiLayout::from_roots(root, root)
        ),
        "pi" => cli!(PiRuntimeAdapter::new(), PiLayout::from_roots(root, root)),
        _ => unreachable!(),
    }
}

struct Fixture {
    state: Arc<HubState>,
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new(peer: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = HubState::new(FlockStore::open(dir.path()).unwrap());
        let kind = if peer == "dsh" {
            assert!(state.runtime_adapter(HarnessKind::DshDesktop).is_some());
            HarnessKind::DshDesktop
        } else {
            let adapter = install_cli(dir.path(), peer, &state);
            let kind = adapter.kind();
            Arc::get_mut(&mut state)
                .unwrap()
                .runtime_adapters
                .insert(kind, adapter);
            kind
        };
        for (id, harness_kind) in [(peer, kind), (SOURCE, HarnessKind::Claude)] {
            state
                .store
                .upsert_peer(&PeerProfile {
                    id: id.into(),
                    display_name: id.into(),
                    aliases: vec![],
                    harness_kind,
                    capabilities: vec![],
                    description: String::new(),
                    endpoint: PeerEndpoint::Local,
                    permissions: PeerPermissions {
                        debounce_ms: 0,
                        max_retries: 0,
                        dispatch_preference: if id == "dsh" {
                            DispatchPreference::AppOnly
                        } else {
                            DispatchPreference::CliOnly
                        },
                        ..Default::default()
                    },
                })
                .unwrap();
        }
        state.store.ensure_room(Some(ROOM), None).unwrap();
        state
            .store
            .add_room_members(ROOM, &[peer.into(), SOURCE.into()])
            .unwrap();
        Self { state, dir }
    }

    async fn send(&self, req: SendMessageRequest) -> SendMessageResponse {
        validate_and_enqueue(&self.state, req).await.unwrap()
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    async fn start(&self, req: SendMessageRequest) -> DeliveryRecord {
        let sent = self.send(req).await;
        self.start_sent(sent).await
    }

    async fn start_sent(&self, mut sent: SendMessageResponse) -> DeliveryRecord {
        assert_eq!(sent.deliveries.len(), 1);
        let d = sent.deliveries.remove(0);
        run_queue_tick(&self.state).await.unwrap();
        let row = timeout(LIMIT, async {
            loop {
                let row = self.row(&d);
                if row.attempts >= 1 || row.status != DeliveryStatus::Dispatched {
                    break row;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("reserved delivery did not start");
        assert!(matches!(
            row.status,
            DeliveryStatus::Dispatched | DeliveryStatus::Delivered
        ));
        assert_eq!(row.attempts, 1);
        row
    }

    async fn delivered(&self, d: &DeliveryRecord) {
        self.delivered_to(d, SID).await;
    }

    async fn delivered_to(&self, d: &DeliveryRecord, session: &str) {
        let row = timeout(LIMIT, async {
            loop {
                let row = self.row(d);
                if row.status != DeliveryStatus::Dispatched {
                    break row;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("adapter did not finish");
        assert_eq!(row.status, DeliveryStatus::Delivered);
        assert_eq!(row.target_session.as_deref(), Some(session));
        assert_eq!(row.attempts, 1);
    }

    fn prompt(&self) -> String {
        let prompt = fs::read_to_string(self.dir.path().join("prompt")).unwrap();
        assert_eq!(prompt.matches(BODY).count(), 1);
        prompt
    }
}

fn request(from: &str, target: &str, content: &str) -> SendMessageRequest {
    SendMessageRequest {
        from_peer: Some(from.into()),
        from_session: (from == SOURCE).then(|| ORIGIN.into()),
        room_id: Some(ROOM.into()),
        room_title: None,
        targets: vec![TargetRoute {
            peer_id: target.into(),
            session_strategy: if target == "human" {
                SessionStrategy::Auto
            } else {
                SessionStrategy::New {
                    title: None,
                    cwd: None,
                }
            },
            model: None,
        }],
        content: content.into(),
        reply_to: None,
        attachments: None,
    }
}

#[tokio::test]
async fn rc04_new_cli_session_routes_before_exit_without_ui() {
    let f = Fixture::new("claude");
    let hold = f.dir.path().join("hold");
    fs::write(&hold, []).unwrap();
    let mut req = request("human", "claude", BODY);
    req.targets[0].session_strategy = SessionStrategy::New {
        title: None,
        cwd: Some(f.dir.path().to_string_lossy().into_owned()),
    };
    let d = f.start(req).await;
    // Busy on the native ID proves that the real parser and discovery callback ran.
    timeout(LIMIT, async {
        while !f
            .state
            .store
            .get_session("claude", SID)
            .unwrap()
            .is_some_and(|s| s.run_state == RunState::Busy)
        {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("CLI discovery barrier");
    assert_eq!(f.state.ui_tx.receiver_count(), 0);
    assert_eq!(f.row(&d).status, DeliveryStatus::Dispatched);
    let active = f.state.latest_active_room_peer_session(ROOM, "claude");
    assert_eq!(
        f.state
            .latest_active_room_peer_session("other-room", "claude"),
        None
    );

    let mut progress = request("claude", "human", "interim update");
    progress.reply_to = Some(d.message_id.clone());
    let mid = f.send(progress).await;
    let sender = f
        .state
        .store
        .get_message(&mid.message_id)
        .unwrap()
        .unwrap()
        .from_session;
    let mut reply = request("human", "claude", "follow up");
    reply.targets[0].session_strategy = SessionStrategy::Auto;
    reply.reply_to = Some(mid.message_id);
    let routed = f.send(reply).await.deliveries.remove(0);
    let before_exit = f.row(&d);
    fs::remove_file(hold).unwrap();
    f.delivered(&d).await;
    f.prompt();
    let cwd = fs::read_to_string(f.dir.path().join("cwd")).unwrap();
    assert_eq!(
        fs::canonicalize(cwd.trim()).unwrap(),
        f.dir.path().canonicalize().unwrap()
    );
    let messages = f.state.store.list_room_messages(ROOM, 20).unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|m| m.content == "interim update")
            .count(),
        1
    );
    let final_replies = messages
        .into_iter()
        .filter(|m| m.content == FINAL)
        .collect::<Vec<_>>();
    check_reply(&final_replies, &d);
    assert_eq!(before_exit.status, DeliveryStatus::Dispatched);
    assert_eq!(routed.target_peer, "claude");
    assert_eq!(
        (sender.as_deref(), routed.target_session.as_deref()),
        (Some(SID), Some(SID)),
        "RC-04 before exit: delivery={:?}, active={active:?}, after exit both CLI and delivery have native ID",
        before_exit.target_session
    );
}

// Exercise the Hub's real socket handler and the bundled DSH runtime. An
// application-level ping is a fence because the socket processes frames in order.
type TestSocket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

struct Desktop {
    addr: std::net::SocketAddr,
    socket: TestSocket,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Desktop {
    async fn connect(f: &Fixture) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/ws/adapter/{peer_id}",
                axum::routing::get(ws_adapter_handler),
            )
            .route("/ws/ui", axum::routing::get(ws_ui_handler))
            .with_state(f.state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (socket, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
            .await
            .unwrap();
        let mut desktop = Self {
            addr,
            socket,
            server,
        };
        desktop.fence().await;
        desktop
    }

    async fn ui(&self) -> TestSocket {
        let (mut ui, _) = connect_async(format!("ws://{}/ws/ui", self.addr))
            .await
            .unwrap();
        next_ui_payload(&mut ui, "snapshot").await;
        ui
    }

    async fn send_raw(&mut self, frame: Value) {
        self.socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
        self.fence().await;
    }

    async fn send(&mut self, frame: WsAdapterMessage) {
        self.socket
            .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
            .await
            .unwrap();
    }

    async fn receive(&mut self) -> WsAdapterMessage {
        timeout(LIMIT, async {
            loop {
                let msg = self.socket.next().await.unwrap().unwrap();
                let frame = serde_json::from_str(msg.to_text().unwrap()).unwrap();
                if let WsAdapterMessage::Ping { ts } = frame {
                    self.send(WsAdapterMessage::Pong { ts }).await;
                } else {
                    return frame;
                }
            }
        })
        .await
        .expect("DSH socket barrier")
    }

    async fn fence(&mut self) {
        self.send(WsAdapterMessage::Ping { ts: 7 }).await;
        assert!(matches!(
            self.receive().await,
            WsAdapterMessage::Pong { ts: 7 }
        ));
    }

    async fn rpc(&mut self, expected: &str, response: Value) -> Value {
        let WsAdapterMessage::RpcRequest { id, method, params } = self.receive().await else {
            panic!("expected DSH RPC {expected}");
        };
        assert_eq!(method, expected);
        self.send(WsAdapterMessage::RpcResponse {
            id,
            ok: true,
            result: Some(response),
            error: None,
        })
        .await;
        params
    }

    async fn inject(&mut self, f: &Fixture, d: &DeliveryRecord) -> String {
        self.rpc("create_session", json!({"session_id":SID})).await;
        let params = self.rpc("inject_prompt", json!({})).await;
        assert_eq!(params["session_id"], SID);
        assert_eq!(params["room_id"], ROOM);
        assert_eq!(params["message_id"], d.message_id);
        assert_eq!(params["from_peer"], SOURCE);
        f.delivered(d).await;
        params["text"].as_str().unwrap().to_owned()
    }

    async fn complete(&mut self, room: &str) {
        self.send(WsAdapterMessage::TurnCompleted {
            peer_id: "dsh".into(),
            session_id: SID.into(),
            room_id: Some(room.into()),
            content: FINAL.into(),
        })
        .await;
        self.fence().await;
    }
}

fn check_reply(messages: &[ChatMessage], d: &DeliveryRecord) {
    assert_eq!(messages.len(), 1);
    let m = &messages[0];
    assert_eq!(m.room_id, ROOM);
    assert_eq!(m.from_peer, d.target_peer);
    assert_eq!(m.from_session.as_deref(), Some(SID));
    assert_eq!(m.reply_to.as_deref(), Some(d.message_id.as_str()));
    assert_eq!(m.content, FINAL);
}

async fn dsh_completion(wait_first: bool) {
    let f = Fixture::new("dsh");
    let mut desktop = Desktop::connect(&f).await;
    let d = f.start(request(SOURCE, "dsh", BODY)).await;
    assert!(desktop.inject(&f, &d).await.contains(BODY));
    let mut ui = f.state.ui_tx.subscribe();
    let inbox = f.state.hub_inbox();
    let wait = inbox.wait_room_messages(
        &f.state.store,
        ROOM,
        Some(SOURCE),
        Some(ORIGIN),
        Some(&d.message_id),
        60,
    );
    tokio::pin!(wait);
    // Creating an async future is lazy. Poll only in the waiter-first ordering.
    if wait_first {
        assert!(poll!(wait.as_mut()).is_pending());
    }
    assert_eq!(
        inbox.has_room_peer_waiter(ROOM, SOURCE, Some(ORIGIN)),
        wait_first
    );
    desktop.complete("foreign-room").await;
    assert_eq!(f.state.store.list_room_messages(ROOM, 10).unwrap().len(), 1);
    desktop.complete(ROOM).await;
    let at_completion = poll!(wait.as_mut());
    desktop.complete(ROOM).await;
    let history = f.state.store.list_room_messages(ROOM, 10).unwrap();
    assert_eq!(history[0].id, d.message_id);
    check_reply(&history[1..], &d);
    let mut published = Vec::new();
    while let Ok(event) = ui.try_recv() {
        if let WsUiEvent::MessageCreated(m) = event {
            assert_eq!(m.channel_id, "main");
            published.push(m.message);
        }
    }
    check_reply(&published, &d);
    assert_eq!(published[0].id, history[1].id);

    // The normal deadline also triggers a history scan. Record readiness *before*
    // any deadline or manual wake, then prove the same waiter can read the row.
    let ready = at_completion.is_ready();
    let observed = match at_completion {
        Poll::Ready(result) => result.unwrap(),
        Poll::Pending => {
            inbox.notify_room(ROOM).await;
            let Poll::Ready(result) = poll!(wait.as_mut()) else {
                panic!("control wake must reveal the stored reply");
            };
            result.unwrap()
        }
    };
    assert!(!observed.timed_out);
    check_reply(&observed.messages, &d);
    assert_eq!(observed.messages[0].id, history[1].id);
    assert!(!inbox.has_room_waiter(ROOM));
    assert!(
        ready,
        "RC-10 history=1 UI=1 waiter=pending after TurnCompleted, same waiter read the reply after explicit notify_room"
    );
}

#[tokio::test]
async fn rc10_completion_before_registration_is_read_from_history() {
    dsh_completion(false).await;
}

#[tokio::test]
async fn rc10_completion_after_registration_wakes_waiter() {
    dsh_completion(true).await;
}

async fn check_envelope(peer: &str) {
    let f = Fixture::new(peer);
    let mut desktop = if peer == "dsh" {
        Some(Desktop::connect(&f).await)
    } else {
        None
    };
    let parent = f.send(request(SOURCE, "human", "prior review")).await;
    let guide = f.dir.path().join("guide.txt");
    fs::write(&guide, "reference").unwrap();
    let mut req = request(SOURCE, peer, BODY);
    req.reply_to = Some(parent.message_id.clone());
    req.attachments = Some(vec![
        Attachment {
            name: "guide.txt".into(),
            mime_type: Some("text/plain".into()),
            uri: Some(format!("file://{}", guide.display())),
            text: None,
        },
        Attachment {
            name: "brief.txt".into(),
            mime_type: Some("text/plain".into()),
            uri: None,
            text: None,
        },
    ]);
    let d = f.start(req).await;
    // Read the original as a room observer so an ACK cannot consume the dispatch.
    let inbox = f.state.hub_inbox();
    let original = inbox
        .wait_room_messages(
            &f.state.store,
            ROOM,
            None,
            None,
            Some(&parent.message_id),
            1,
        )
        .await
        .unwrap();
    let m = &original.messages[0];
    assert_eq!(m.id, d.message_id);
    assert_eq!(m.from_session.as_deref(), Some(ORIGIN));
    assert_eq!(m.reply_to.as_deref(), Some(parent.message_id.as_str()));
    assert_eq!(m.attachments.len(), 2);
    assert!(m.attachments[0].uri.is_some());
    assert!(m.attachments[1].uri.is_none() && m.attachments[1].text.is_none());
    let prompt = if let Some(desktop) = desktop.as_mut() {
        let text = desktop.inject(&f, &d).await;
        desktop.complete(ROOM).await;
        text
    } else {
        f.delivered(&d).await;
        f.prompt()
    };
    // Use the post-completion order to keep this check independent of RC-10.
    let reply = inbox
        .wait_room_messages(
            &f.state.store,
            ROOM,
            Some(SOURCE),
            Some(ORIGIN),
            Some(&d.message_id),
            1,
        )
        .await
        .unwrap();
    check_reply(&reply.messages, &d);
    assert_eq!(d.target_peer, peer);
    assert!(prompt.contains(ROOM) && prompt.contains(SOURCE) && prompt.contains(BODY));
    // DSH carries the current message ID in the RPC, checked by inject().
    // The input's parent and the target of the next reply are distinct IDs.
    if peer != "dsh" {
        assert!(prompt.contains(&d.message_id));
    }
    let marked = prompt.lines().any(|line| {
        let lower = line.to_lowercase();
        lower.contains("brief.txt")
            && [
                "unavailable",
                "missing",
                "inaccessible",
                "not available",
                "不可用",
                "缺失",
            ]
            .iter()
            .any(|word| lower.contains(word))
    });
    let fields = [
        ("from_session", prompt.contains(ORIGIN)),
        ("parent reply_to", prompt.contains(&parent.message_id)),
        ("available attachment", prompt.contains("guide.txt")),
        ("unavailable attachment", prompt.contains("brief.txt")),
        ("unavailable marker", marked),
    ];
    let absent: Vec<_> = fields
        .into_iter()
        .filter_map(|(name, present)| (!present).then_some(name))
        .collect();
    assert!(
        absent.is_empty(),
        "RC-15 {peer} missing from injected prompt: {absent:?}"
    );
}

macro_rules! envelope_cases {
    ($($test:ident => $peer:literal),+ $(,)?) => {
        $(
            #[tokio::test]
            async fn $test() {
                check_envelope($peer).await;
            }
        )+
    };
}

envelope_cases! {
    rc15_dsh => "dsh",
    rc15_codex => "chatgpt",
    rc15_claude => "claude",
    rc15_grok => "grok",
    rc15_zcode => "zcode",
    rc15_qoder => "qoder",
    rc15_codebuddy => "codebuddy_cn",
    rc15_pi => "pi",
    rc15_kimi => "kimi",
}

impl Desktop {
    async fn inject_as(
        &mut self,
        f: &Fixture,
        sent: SendMessageResponse,
        sid: &str,
        channel: &str,
    ) -> Value {
        let d = f.start_sent(sent).await;
        self.rpc("create_session", json!({"session_id":sid})).await;
        let p = self.rpc("inject_prompt", json!({})).await;
        assert_eq!(p["room_id"], ROOM);
        assert_eq!(p["message_id"], d.message_id);
        assert_eq!(p["session_id"], sid);
        assert_eq!(p["channel_id"], channel);
        assert!(
            p["text"]
                .as_str()
                .unwrap()
                .contains(&format!("channel_id={channel}"))
        );
        f.delivered_to(&d, sid).await;
        p
    }

    async fn complete_as(&mut self, p: &Value, content: &str, tokens: u64) {
        let frame = json!({
            "type":"turn_completed","peer_id":"dsh","room_id":p["room_id"],"session_id":p["session_id"],
            "message_id":p["message_id"],"request_id":p["request_id"],"content":content,
            "token_usage":{"total_tokens":tokens},
        });
        self.send_raw(frame).await;
    }
}

async fn next_ui_payload(ui: &mut TestSocket, kind: &str) -> Value {
    timeout(LIMIT, async {
        loop {
            let msg = ui.next().await.unwrap().unwrap();
            let frame: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            if frame["type"] == kind {
                return frame["payload"].clone();
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing UI event {kind}"))
}

#[tokio::test]
async fn t11_dsh_opposite_completion_order_keeps_channels_usage_and_notifications_separate() {
    use flock_hub::queue::{ChannelSendRequest, validate_and_enqueue_channel};
    let f = Fixture::new("dsh");
    let mut desktop = Desktop::connect(&f).await;
    let sent = f.send(request("human", "dsh", "task-A")).await;
    let a = desktop.inject_as(&f, sent, "session-A", "main").await;
    let mut child = ChannelSendRequest::from(request("human", "dsh", "task-B"));
    child.channel_peers = Some(vec![SOURCE.into(), "dsh".into()]);
    let sent = validate_and_enqueue_channel(&f.state, child).await.unwrap();
    let channel_b = sent.channel_id;
    assert_ne!(channel_b, "main");
    let b = desktop
        .inject_as(&f, sent.response, "session-B", &channel_b)
        .await;
    let inbox = f.state.hub_inbox();
    let mut ui = f.state.ui_tx.subscribe();
    let wait_a = inbox.wait_room_messages_in_channel(
        &f.state.store,
        ROOM,
        "main",
        Some("human"),
        None,
        a["message_id"].as_str(),
        60,
    );
    let wait_b = inbox.wait_room_messages_in_channel(
        &f.state.store,
        ROOM,
        &channel_b,
        Some("human"),
        None,
        b["message_id"].as_str(),
        60,
    );
    tokio::pin!(wait_a, wait_b);
    assert!(poll!(wait_a.as_mut()).is_pending());
    assert!(poll!(wait_b.as_mut()).is_pending());

    // A delayed callback from an older attempt cannot release the new turn.
    let mut stale = b.clone();
    stale["request_id"] = json!("old-attempt");
    desktop.complete_as(&stale, "incorrect", 999).await;
    assert!(poll!(wait_b.as_mut()).is_pending());
    assert_eq!(
        f.state
            .store
            .get_session("dsh", "session-B")
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Busy
    );

    desktop.complete_as(&b, "answer-B", 22).await;
    let Poll::Ready(observed) = poll!(wait_b.as_mut()) else {
        panic!("B waited past socket fence")
    };
    let observed = observed.unwrap();
    assert_eq!(observed.messages.len(), 1);
    let result_b = &observed.messages[0];
    assert_eq!(result_b.from_session.as_deref(), Some("session-B"));
    assert_eq!(result_b.reply_to.as_deref(), b["message_id"].as_str());
    assert_eq!(result_b.content, "answer-B");
    assert_eq!(result_b.token_usage.as_ref().unwrap().total_tokens, 22);
    assert!(poll!(wait_a.as_mut()).is_pending());

    desktop.complete_as(&b, "answer-B", 999).await;
    assert!(poll!(wait_a.as_mut()).is_pending());
    desktop.complete_as(&a, "answer-A", 11).await;
    let Poll::Ready(observed) = poll!(wait_a.as_mut()) else {
        panic!("A waited past socket fence")
    };
    let observed = observed.unwrap();
    assert_eq!(observed.messages.len(), 1);
    let result_a = &observed.messages[0];
    assert_eq!(result_a.from_session.as_deref(), Some("session-A"));
    assert_eq!(result_a.reply_to.as_deref(), a["message_id"].as_str());
    assert_eq!(result_a.content, "answer-A");
    assert_eq!(result_a.token_usage.as_ref().unwrap().total_tokens, 11);
    assert_eq!(f.state.store.list_room_messages(ROOM, 10).unwrap().len(), 4);
    let mut published = Vec::new();
    while let Ok(event) = ui.try_recv() {
        if let WsUiEvent::MessageCreated(row) = event {
            published.push((row.channel_id, row.message.id));
        }
    }
    assert_eq!(
        published,
        [
            (channel_b.clone(), result_b.id.clone()),
            ("main".into(), result_a.id.clone())
        ]
    );
}

#[tokio::test]
async fn t11_explicit_reply_and_repeated_dsh_completion_publish_once() {
    let f = Fixture::new("dsh");
    let mut desktop = Desktop::connect(&f).await;
    let sent = f.send(request("human", "dsh", BODY)).await;
    let parent = sent.message_id.clone();
    let p = desktop.inject_as(&f, sent, SID, "main").await;
    let mut ui = f.state.ui_tx.subscribe();
    let mut response = request("dsh", "human", FINAL);
    response.from_session = Some(SID.into());
    response.reply_to = Some(parent);
    let sent = f.send(response).await;
    desktop.complete_as(&p, FINAL, 33).await;
    desktop.complete_as(&p, FINAL, 99).await;
    let rows = f.state.store.list_room_messages(ROOM, 20).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].id, sent.message_id);
    assert_eq!(
        rows[1].token_usage.as_ref().map(|u| u.total_tokens),
        Some(33)
    );
    let mut published = Vec::new();
    let mut updated = Vec::new();
    while let Ok(event) = ui.try_recv() {
        match event {
            WsUiEvent::MessageCreated(row) => published.push(row.message.id),
            WsUiEvent::MessageUpdated(row) => {
                assert_eq!(row.channel_id, "main");
                updated.push((
                    row.message.id,
                    row.message.token_usage.unwrap().total_tokens,
                ));
            }
            _ => {}
        }
    }
    assert_eq!(published, [sent.message_id.clone()]);
    assert_eq!(updated, [(sent.message_id, 33)]);
}

#[tokio::test]
async fn t10_gui_stop_after_progress_flushes_final_once_in_original_channel() {
    use flock_adapter_antigravity::AntigravityHookPayload;
    use flock_hub::queue::{ChannelSendRequest, validate_and_enqueue_channel};
    let dir = tempfile::tempdir().unwrap();
    let state = HubState::new(FlockStore::open(dir.path()).unwrap());
    state.store.ensure_room(Some(ROOM), None).unwrap();
    state
        .store
        .add_room_members(ROOM, &["antigravity".into(), "claude".into()])
        .unwrap();
    state.spawn_antigravity_reply_worker();
    let mut prompt = ChannelSendRequest::from(request("human", "antigravity", BODY));
    prompt.channel_peers = Some(vec!["antigravity".into(), "claude".into()]);
    let sent = validate_and_enqueue_channel(&state, prompt).await.unwrap();
    let parent = sent.response.message_id;
    let transcript = dir.path().join("transcript.jsonl");
    fs::write(&transcript, "").unwrap();
    let adapter = state.antigravity_adapter();
    adapter
        .tailer()
        .start_tail_with_reply_tracking(
            None,
            "antigravity".into(),
            SID.into(),
            ROOM.into(),
            parent.clone(),
            "human".into(),
            0,
            flock_core::now_unix_ms(),
            transcript.clone(),
            true,
        )
        .await;
    let mut progress = request("antigravity", "human", "interim update");
    progress.reply_to = Some(parent.clone());
    progress.from_session = Some(SID.into());
    let update = validate_and_enqueue(&state, progress).await.unwrap();
    assert!(adapter.tailer().is_tailing(SID).await);
    let inbox = state.hub_inbox();
    let wait = inbox.wait_room_messages_in_channel(
        &state.store,
        ROOM,
        &sent.channel_id,
        Some("human"),
        None,
        Some(&update.message_id),
        60,
    );
    tokio::pin!(wait);
    assert!(poll!(wait.as_mut()).is_pending());
    let mut line =
        json!({"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":FINAL})
            .to_string();
    line.push(char::from(10));
    fs::write(&transcript, line).unwrap();
    let event = AntigravityHookPayload {
        conversation_id: Some(SID.into()),
        fully_idle: Some(true),
        continuation_active: Some(false),
        transcript_path: Some(transcript.to_string_lossy().into_owned()),
        ..Default::default()
    };
    for _ in 0..2 {
        adapter.handle_hook("Stop", &event, None).await.unwrap();
    }
    let final_row = timeout(LIMIT, wait)
        .await
        .expect("Stop did not wake waiter")
        .unwrap();
    assert_eq!(final_row.messages.len(), 1);
    let reply = &final_row.messages[0];
    assert_eq!(reply.reply_to.as_deref(), Some(parent.as_str()));
    assert_eq!(reply.content, FINAL);
    assert_eq!(reply.from_session.as_deref(), Some(SID));
    assert_eq!(
        state.store.message_channel_id(ROOM, &reply.id).unwrap(),
        Some(sent.channel_id.clone())
    );
    assert_eq!(state.store.list_room_messages(ROOM, 10).unwrap().len(), 3);
}

#[tokio::test]
async fn t05_dsh_completion_before_injection_ack_uses_discovered_session() {
    let f = Fixture::new("dsh");
    let mut desktop = Desktop::connect(&f).await;
    let claim = f.start(request("human", "dsh", BODY)).await;
    desktop
        .rpc("create_session", json!({"session_id":SID}))
        .await;
    let WsAdapterMessage::RpcRequest { id, method, params } = desktop.receive().await else {
        panic!("expected injection");
    };
    assert_eq!(method, "inject_prompt");
    let running = f.row(&claim);
    assert_eq!(running.status, DeliveryStatus::Dispatched);
    assert_eq!(running.target_session.as_deref(), Some(SID));
    assert_eq!(running.attempts, 1);
    desktop.complete_as(&params, FINAL, 17).await;
    desktop
        .send(WsAdapterMessage::RpcResponse {
            id,
            ok: true,
            result: Some(json!({})),
            error: None,
        })
        .await;
    f.delivered(&claim).await;
    let rows = f.state.store.list_room_messages(ROOM, 20).unwrap();
    check_reply(&rows[1..], &claim);
    assert_eq!(
        f.state
            .store
            .get_session("dsh", SID)
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Idle
    );
}

#[tokio::test]
async fn t05_cli_failure_after_discovery_finishes_current_attempt_once() {
    let f = Fixture::new("claude");
    let hold = f.dir.path().join("hold");
    fs::write(&hold, []).unwrap();
    fs::write(f.dir.path().join("fail"), []).unwrap();
    let d = f.start(request("human", "claude", BODY)).await;
    timeout(LIMIT, async {
        while f.row(&d).target_session.as_deref() != Some(SID) {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("CLI discovery barrier");
    let running = f.row(&d);
    assert_eq!(running.status, DeliveryStatus::Dispatched);
    fs::remove_file(hold).unwrap();
    let failed = timeout(LIMIT, async {
        loop {
            let row = f.row(&d);
            if row.status != DeliveryStatus::Dispatched {
                break row;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("CLI failure did not resolve the running attempt");
    assert_eq!(failed.status, DeliveryStatus::Failed);
    assert_eq!(failed.attempts, 1);
    assert_eq!(failed.target_session.as_deref(), Some(SID));
    assert!(
        failed
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("controlled adapter failure")
    );
    assert_eq!(
        f.state
            .store
            .get_session("claude", SID)
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Idle
    );
    f.prompt();
}

#[tokio::test]
async fn t12_ui_socket_preserves_message_envelope_and_child_channel_in_stream() {
    use flock_hub::queue::{ChannelSendRequest, validate_and_enqueue_channel};
    let f = Fixture::new("dsh");
    let mut desktop = Desktop::connect(&f).await;
    let mut ui = desktop.ui().await;
    let mut request = request(SOURCE, "dsh", BODY);
    request.attachments = Some(vec![Attachment {
        name: "note.txt".into(),
        mime_type: Some("text/plain".into()),
        text: Some("review".into()),
        uri: None,
    }]);
    let mut child = ChannelSendRequest::from(request);
    child.channel_peers = Some(vec![SOURCE.into(), "dsh".into()]);
    let sent = validate_and_enqueue_channel(&f.state, child).await.unwrap();
    let incoming = next_ui_payload(&mut ui, "message_created").await;
    assert_eq!(incoming["id"], sent.response.message_id);
    assert_eq!(incoming["channel_id"], sent.channel_id);
    assert_eq!(incoming["from_session"], ORIGIN);
    assert_eq!(incoming["targets"], json!(["dsh"]));
    assert_eq!(incoming["expected_reply_to"], SOURCE);
    assert_eq!(incoming["attachments"][0]["name"], "note.txt");
    assert_eq!(incoming["action_required"], false);
    assert_eq!(incoming["claimed_now"], false);
    let p = desktop
        .inject_as(&f, sent.response, SID, &sent.channel_id)
        .await;
    desktop.send_raw(json!({
        "type": "stream_delta", "peer_id": "dsh", "session_id": SID, "request_id": "old-attempt",
        "room_id": ROOM, "message_id": p["message_id"], "delta": "stale"
    })).await;
    desktop
        .send_raw(json!({
            "type": "stream_delta", "peer_id": "dsh", "session_id": SID,
            "room_id": ROOM, "message_id": "foreign-parent", "delta": "wrong"
        }))
        .await;
    desktop
        .send_raw(json!({
            "type": "stream_delta", "peer_id": "dsh", "session_id": SID,
            "room_id": ROOM, "delta": "correct"
        }))
        .await;
    let stream = next_ui_payload(&mut ui, "stream_delta").await;
    assert_eq!(stream["channel_id"], sent.channel_id);
    assert_eq!(stream["message_id"], p["message_id"]);
    assert_eq!(stream["delta"], "correct");
    desktop.complete_as(&p, FINAL, 44).await;
    let final_row = next_ui_payload(&mut ui, "message_created").await;
    assert_eq!(final_row["channel_id"], sent.channel_id);
    assert_eq!(final_row["reply_to"], p["message_id"]);
    assert_eq!(final_row["from_session"], SID);
    assert_eq!(final_row["content"], FINAL);
    assert_eq!(final_row["token_usage"]["total_tokens"], 44);
}

#[tokio::test]
async fn t11_failed_generation_releases_session_but_cannot_finish_the_next_request() {
    let f = Fixture::new("dsh");
    let mut desktop = Desktop::connect(&f).await;
    let sent = f.send(request("human", "dsh", BODY)).await;
    let first = desktop.inject_as(&f, sent, SID, "main").await;
    let failed = json!({
        "type":"session_state_changed", "peer_id":"dsh", "session_id": SID,
        "run_state":"idle", "failed_request_id": first["request_id"]
    });
    desktop.send_raw(failed.clone()).await;
    assert_eq!(
        f.state
            .store
            .get_session("dsh", SID)
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Idle
    );
    let mut req = request("human", "dsh", "next question");
    req.targets[0].session_strategy = SessionStrategy::Existing {
        session_id: SID.into(),
        fallback_to_new: false,
    };
    let (d, _) = tokio::join!(
        f.start(req),
        desktop.rpc(
            "list_sessions",
            json!([{"session_id": SID, "run_state": "idle"}])
        )
    );
    let second = desktop.rpc("inject_prompt", json!({})).await;
    f.delivered(&d).await;
    desktop.send_raw(failed).await;
    desktop.complete_as(&first, "stale", 99).await;
    assert_eq!(
        f.state
            .store
            .get_session("dsh", SID)
            .unwrap()
            .unwrap()
            .run_state,
        RunState::Busy
    );
    desktop.complete_as(&second, FINAL, 71).await;
    let rows = f.state.store.list_room_messages(ROOM, 20).unwrap();
    assert_eq!(rows.len(), 3);
    check_reply(&rows[2..], &d);
}

#[tokio::test]
async fn t11_dsh_cancel_rejects_mismatched_ack_and_discards_only_confirmed_late_results() {
    for (ack, confirmed) in [
        (json!({"cancelled":true,"session_id":"other"}), false),
        (json!({"cancelled":false,"session_id":SID}), false),
        (json!({"cancelled":true,"session_id":SID}), true),
    ] {
        let f = Fixture::new("dsh");
        let mut desktop = Desktop::connect(&f).await;
        let sent = f.send(request("human", "dsh", BODY)).await;
        let p = desktop.inject_as(&f, sent, SID, "main").await;
        let adapter = f.state.runtime_adapter(HarnessKind::DshDesktop).unwrap();
        let peer = f.state.store.get_peer("dsh").unwrap().unwrap();
        let (result, params) = tokio::join!(
            adapter.cancel_session(&peer, SID),
            desktop.rpc("cancel_session", ack),
        );
        assert_eq!(params["session_id"], SID);
        assert_eq!(result.is_ok(), confirmed);
        desktop.complete_as(&p, FINAL, 53).await;
        let rows = f.state.store.list_room_messages(ROOM, 20).unwrap();
        assert_eq!(rows.len(), if confirmed { 1 } else { 2 });
        if !confirmed {
            assert_eq!(rows[1].content, FINAL);
        }
    }
}
