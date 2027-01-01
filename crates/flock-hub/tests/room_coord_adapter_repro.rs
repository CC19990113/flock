//! Offline adapter regressions. Only the native executable / desktop is simulated.
#![cfg(all(unix, feature = "bundled-adapters"))]

use flock_adapter_claude::{ClaudeLayout, ClaudeRuntimeAdapter};
use flock_adapter_codebuddy::{CodeBuddyLayout, CodeBuddyRuntimeAdapter, CodeBuddyVariant};
use flock_adapter_codex::{CodexLayout, CodexRuntimeAdapter, CodexTransportMode};
use flock_adapter_grok::{GrokLayout, GrokRuntimeAdapter};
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
use flock_hub::{HubState, ws::ws_adapter_handler};
use flock_store::FlockStore;
use futures_util::{SinkExt, StreamExt, poll};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Arc, task::Poll, time::Duration};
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
    let bin = root.join(peer);
    let output = match peer {
        "chatgpt" => json!({"type":"item.completed","thread_id":SID,
            "item":{"type":"agent_message","id":"item","text":FINAL}}),
        "pi" => json!({"type":"message_end","session_id":SID,
            "message":{"role":"assistant","content":[{"type":"text","text":FINAL}]}}),
        "zcode" => json!({"type":"turn.completed","sessionId":SID,"payload":{"response":FINAL}}),
        _ => json!({"type":"result","subtype":"success","session_id":SID,"result":FINAL}),
    };
    let init = json!({"type":"system","subtype":"init","session_id":SID});
    let script = format!(
        r#"#!/bin/sh
set -eu
if [ "$1" = "--help" ]; then
    echo 'Usage: --cli -p --print --output-format'
    exit 0
fi
root=${{0%/*}}
for arg in "$@"; do
    case "$arg" in
        *'{BODY}'*) printf '%s\n' "$arg" >> "$root/prompt" ;;
    esac
done
if [ -e "$root/hold" ]; then
    printf '%s\n' '{init}' '{init}'
    while [ -e "$root/hold" ]; do /bin/sleep 0.02; done
fi
printf '%s\n' '{output}'
"#
    );
    fs::write(&bin, script).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();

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
        Self { state, dir }
    }

    async fn send(&self, req: SendMessageRequest) -> SendMessageResponse {
        validate_and_enqueue(&self.state, req).await.unwrap()
    }

    fn row(&self, d: &DeliveryRecord) -> DeliveryRecord {
        self.state.store.get_delivery(&d.id).unwrap().unwrap()
    }

    async fn start(&self, req: SendMessageRequest) -> DeliveryRecord {
        let mut sent = self.send(req).await;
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
        assert_eq!(row.target_session.as_deref(), Some(SID));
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
    let d = f.start(request("human", "claude", BODY)).await;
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
struct Desktop {
    socket: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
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
            .with_state(f.state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let (socket, _) = connect_async(format!("ws://{addr}/ws/adapter/dsh"))
            .await
            .unwrap();
        let mut desktop = Self { socket, server };
        desktop.fence().await;
        desktop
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
            published.push(m);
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
}
