//! Exercise the production scheduler via loopback HTTP and WebSockets. Gates are
//! in the scanner, so no test depends on winning a race against a short index.
use axum::extract::ConnectInfo;
use flock_core::{
    SessionGraphProgressPayload, SessionGraphSyncRequest, SessionGraphUserConfig, WsUiEvent,
};
use flock_hub::{HubState, LiveHarnessManager, build_router};
use flock_sessiongraph::{
    DiscoveredSession, ParseLimits, ParsedSession, SessionGraphConfig, SessionGraphEngine,
    SessionSourceScanner,
};
use flock_store::FlockStore;
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{
    fs,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::{Barrier, broadcast, oneshot},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const WAIT: Duration = Duration::from_secs(15);
const SOURCE: &str = "antigravity";

#[derive(PartialEq, Clone, Copy)]
enum Stage {
    Discovery,
    Scanned,
    Parsing,
}

enum Action {
    Resume,
    Panic,
}

struct Gate {
    stage: Stage,
    ready: oneshot::Sender<()>,
    resume: mpsc::Receiver<Action>,
}

#[derive(Default)]
struct Probe {
    scans: AtomicUsize,
    gate: Mutex<Option<Gate>>,
}

impl Probe {
    fn pause(&self, stage: Stage) -> (oneshot::Receiver<()>, mpsc::Sender<Action>) {
        let (ready, entered) = oneshot::channel();
        let (release, resume) = mpsc::channel();
        let gate = Gate {
            stage,
            ready,
            resume,
        };
        assert!(self.gate.lock().unwrap().replace(gate).is_none());
        (entered, release)
    }

    fn checkpoint(&self, stage: Stage) {
        let gate = self.gate.lock().unwrap().take_if(|g| g.stage == stage);
        if let Some(gate) = gate {
            let _ = gate.ready.send(());
            match gate.resume.recv_timeout(WAIT) {
                Ok(Action::Resume) | Err(mpsc::RecvTimeoutError::Disconnected) => {}
                Ok(Action::Panic) => panic!("injected scanner failure"),
                Err(mpsc::RecvTimeoutError::Timeout) => panic!("scanner gate timed out"),
            }
        }
    }
}

// Delegate discovery and parsing to the actual scanner on a temporary source root.
struct Scanner {
    engine: SessionGraphEngine,
    probe: Arc<Probe>,
}

impl Scanner {
    fn inner(&self) -> &dyn SessionSourceScanner {
        self.engine
            .scanners()
            .iter()
            .find(|s| s.source_id() == SOURCE)
            .unwrap()
            .as_ref()
    }
}

impl SessionSourceScanner for Scanner {
    fn source_id(&self) -> &'static str {
        SOURCE
    }

    fn scan(&self, cfg: &SessionGraphConfig) -> Vec<DiscoveredSession> {
        self.probe.scans.fetch_add(1, Ordering::SeqCst);
        self.probe.checkpoint(Stage::Discovery);
        let sessions = self.inner().scan(cfg);
        self.probe.checkpoint(Stage::Scanned);
        sessions
    }

    fn parse(
        &self,
        item: &DiscoveredSession,
        limits: &ParseLimits,
    ) -> Result<ParsedSession, String> {
        self.probe.checkpoint(Stage::Parsing);
        self.inner().parse(item, limits)
    }
}

struct Fixture {
    state: Arc<HubState>,
    probe: Arc<Probe>,
    _dir: tempfile::TempDir,
}

impl Fixture {
    fn new(count: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("brain");
        for i in 0..count {
            let logs = root
                .join(format!("session-{i}"))
                .join(".system_generated/logs");
            fs::create_dir_all(&logs).unwrap();
            let turn = json!({"step_index":0, "type":"USER_INPUT", "created_at":"2026-12-03T12:00:00Z", "content":format!("scheduler test {i}")});
            fs::write(logs.join("transcript.jsonl"), turn.to_string()).unwrap();
        }
        let mut cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
        cfg.antigravity_root = Some(root);
        cfg.num_threads = 2;
        let probe = Arc::new(Probe::default());
        let mut engine = SessionGraphEngine::new(cfg.clone());
        engine.replace_scanner(Box::new(Scanner {
            engine: SessionGraphEngine::new(cfg),
            probe: probe.clone(),
        }));
        let state = HubState::with_options(
            FlockStore::open(dir.path()).unwrap(),
            None,
            Arc::new(engine),
            dir.path().join("setup.json"),
            Arc::new(LiveHarnessManager),
        );
        Self {
            state,
            probe,
            _dir: dir,
        }
    }

    fn save(&self, source: &str) -> Vec<u8> {
        self.state
            .save_sessiongraph_user_config(&SessionGraphUserConfig {
                initialized: true,
                enabled_sources: vec![source.to_owned()],
                updated_at: 1,
            })
            .unwrap();
        self.config_bytes()
    }

    fn config_bytes(&self) -> Vec<u8> {
        fs::read(&self.state.sessiongraph_config_path).unwrap()
    }

    fn scans(&self) -> usize {
        self.probe.scans.load(Ordering::SeqCst)
    }

    async fn serve(&self) -> Server {
        Server::start(build_router(self.state.clone())).await
    }
}

struct Server {
    addr: SocketAddr,
    client: Client,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    async fn start(router: axum::Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let client = Client::builder().no_proxy().timeout(WAIT).build().unwrap();
        Self { addr, client, task }
    }

    fn url(&self, route: &str) -> String {
        format!("http://{}/api/v1/sessiongraph/{route}", self.addr)
    }

    fn post(&self, route: &str, body: Value) -> RequestBuilder {
        self.client.post(self.url(route)).json(&body)
    }

    async fn sync(&self) -> Value {
        ok(self.post("sync", json!({"sources":[SOURCE], "force":true}))).await
    }

    async fn cancel(&self, id: &Value) -> Value {
        ok(self.post("sync/cancel", json!({"run_id":id}))).await
    }

    async fn status(&self) -> Value {
        ok(self.client.get(self.url("sync-status"))).await
    }

    async fn terminal(&self, run: &Value, phase: &str) -> Value {
        timeout(WAIT, async {
            loop {
                let snapshot = self.status().await;
                assert_eq!(snapshot["run_seq"], run["run_seq"]);
                let p = &snapshot["progress"];
                assert_eq!(p["run_id"], run["run_id"]);
                if snapshot["syncing"] == false {
                    assert_eq!(p["phase"], phase, "{snapshot}");
                    assert_eq!(snapshot["last_error"], p["error"]);
                    return snapshot;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("no terminal sync status")
    }
}

async fn ok(request: RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn rejected(request: RequestBuilder, expected: StatusCode) {
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), expected, "{}", response.url());
}

#[tokio::test]
async fn zero_limit_cannot_start_an_index() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    // Regression: only the upper bound was checked, including on the index path.
    rejected(
        server.post(
            "query",
            json!({"operation":"index","limit":0,"source":SOURCE}),
        ),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(server.status().await["run_seq"], 0);
    assert_eq!(fixture.scans(), 0);
}

#[tokio::test]
async fn stale_cancellation_cannot_stop_a_new_run() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    let first = server.sync().await;
    server.terminal(&first, "done").await;
    let (entered, release) = fixture.probe.pause(Stage::Scanned);
    let next = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    assert_ne!(first["run_id"], next["run_id"]);
    // Regression: the route used to ignore the supplied ID and cancel the current owner.
    let stale = server.cancel(&first["run_id"]).await;
    assert_eq!(stale["cancelled"], false, "{stale}");
    assert_eq!(stale["run_id"], next["run_id"]);
    let stale_query = ok(server.client.post(server.url(&format!(
        "sync/cancel?run_id={}",
        first["run_id"].as_str().unwrap()
    ))))
    .await;
    assert_eq!(stale_query["cancelled"], false);
    release.send(Action::Resume).unwrap();
    server.terminal(&next, "done").await;
}

#[tokio::test]
async fn malformed_targets_never_degrade_to_cancel_current() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    let (entered, release) = fixture.probe.pause(Stage::Discovery);
    let run = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    for body in [
        json!({"run_id":null}),
        json!({"run_id":""}),
        json!({"run_id":"  "}),
        json!({"RUN_ID":run["run_id"]}),
        json!({"runId":false}),
        json!({"run_id":[run["run_id"]]}),
        json!({"runId":42}),
        json!({"run_id":run["run_id"],"runId":"other"}),
        json!({"run":1}),
        json!([]),
    ] {
        rejected(server.post("sync/cancel", body), StatusCode::BAD_REQUEST).await;
    }
    rejected(
        server.post("sync/cancel?run_id=other", json!({"run_id":run["run_id"]})),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for body in [
        "  ",
        "{",
        "null",
        r#"{"run_id":"other","run_id":"other"}"#,
        r#"{"runId":"first","runId":"second"}"#,
    ] {
        rejected(
            server
                .client
                .post(server.url("sync/cancel"))
                .header("content-type", "application/json")
                .body(body),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    for query in [
        "run_id=",
        "runId=%20",
        "run_id=a&run_id=a",
        "run_id=a&runId=b",
        "RUN_ID=other",
    ] {
        rejected(
            server
                .client
                .post(server.url(&format!("sync/cancel?{query}"))),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    let id = run["run_id"].as_str().unwrap();
    for other in [
        id.to_ascii_uppercase(),
        id.replacen("sg-1-", "sg-2-", 1),
        "unrelated".into(),
    ] {
        let wrong = ok(server.post("sync/cancel", json!({"runId":other}))).await;
        assert_eq!(wrong, json!({"cancelled":false, "run_id":id}));
    }
    let matching = ok(server.post(&format!("sync/cancel?run_id={id}"), json!({"runId":id}))).await;
    assert_eq!(matching["cancelled"], true);
    assert_eq!(matching["run_id"], run["run_id"]);
    release.send(Action::Resume).unwrap();
    let terminal = server.terminal(&run, "error").await;
    assert_eq!(
        server.cancel(&run["run_id"]).await,
        json!({"run_id":null, "cancelled":false})
    );
    assert_eq!(server.status().await, terminal);
}

#[tokio::test]
async fn empty_and_query_only_cancellation_keep_the_legacy_response() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    for mode in ["empty", "object", "query"] {
        let (entered, release) = fixture.probe.pause(Stage::Scanned);
        let run = server.sync().await;
        timeout(WAIT, entered).await.unwrap().unwrap();
        let id = run["run_id"].as_str().unwrap();
        let request = server.client.post(server.url("sync/cancel"));
        let request = match mode {
            "empty" => request,
            "object" => request.json(&json!({})),
            _ => request.query(&[("run_id", id)]),
        };
        assert_eq!(ok(request).await, json!({"cancelled":true, "run_id":id}));
        release.send(Action::Resume).unwrap();
        let end = server.terminal(&run, "error").await;
        let idle = ok(server.client.post(server.url("sync/cancel"))).await;
        assert_eq!(idle, json!({"cancelled":false,"run_id":null}));
        assert_eq!(server.status().await, end);
    }
}

async fn progress(rx: &mut broadcast::Receiver<WsUiEvent>) -> SessionGraphProgressPayload {
    timeout(WAIT, async {
        loop {
            if let WsUiEvent::SessionGraphProgress(p) = rx.recv().await.unwrap() {
                return p;
            }
        }
    })
    .await
    .expect("missing progress event")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mixed_http_race_has_one_scanner_one_owner_and_one_terminal() {
    const N: usize = 32;
    let fixture = Fixture::new(4);
    let server = fixture.serve().await;
    let mut events = fixture.state.ui_tx.subscribe();
    let (entered, release) = fixture.probe.pause(Stage::Discovery);
    let barrier = Arc::new(Barrier::new(N));
    let mut clients = JoinSet::new();
    for i in 0..N {
        let request = if i % 2 == 0 {
            server.post("sync", json!({"sources":[SOURCE]}))
        } else {
            server.post(
                "query",
                json!({"operation":" Index ", "sources":[SOURCE, "dsh"]}),
            )
        };
        let start = barrier.clone();
        clients.spawn(async move {
            start.wait().await;
            ok(request).await
        });
    }
    timeout(WAIT, entered).await.unwrap().unwrap();
    let initial = progress(&mut events).await;
    assert_eq!(initial.phase, "discovering");
    // Only an index winner waits for its report. The initial source list
    // distinguishes that case without timing assumptions or polling clients.
    let query_won = initial.per_source.len() == 2;
    let mut responses = vec![];
    while clients.len() > usize::from(query_won) {
        responses.push(
            timeout(WAIT, clients.join_next())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        );
    }
    assert_eq!(fixture.scans(), 1);
    assert_eq!(server.status().await["syncing"], true);
    release.send(Action::Resume).unwrap();
    if query_won {
        let report = timeout(WAIT, clients.join_next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(report["sessions"], 4);
        assert_eq!(report["started"], true);
        responses.push(report);
    }
    assert_eq!(responses.len(), N);
    assert_eq!(responses.iter().filter(|r| r["started"] == true).count(), 1);
    for r in &responses {
        assert!(r["started"].is_boolean());
        assert_eq!(r["run_id"], initial.run_id);
        assert_eq!(r["run_seq"], 1);
    }
    let done = server.terminal(&responses[0], "done").await;
    assert_eq!(done["progress"]["report"]["sessions"], 4);
    assert_eq!(fixture.scans(), 1);
    let mut terminals = 0;
    while let Ok(event) = events.try_recv() {
        if let WsUiEvent::SessionGraphProgress(p) = event {
            assert_eq!(p.run_id, initial.run_id);
            assert_eq!(terminals, 0, "event after terminal");
            assert_ne!(p.phase, "error");
            terminals += usize::from(p.phase == "done");
        }
    }
    assert_eq!(terminals, 1);
    let next = ok(server.post(
        "query",
        json!({"operation":"index","source":SOURCE,"force":true}),
    ))
    .await;
    assert_eq!(next["started"], true);
    assert_eq!(next["run_seq"], 2);
    assert_ne!(next["run_id"], initial.run_id);
    assert_eq!(next["sessions"], 4);
    server.terminal(&next, "done").await;
    assert_eq!(fixture.scans(), 2);
}

#[tokio::test]
async fn repeated_cancel_before_writing_preserves_setup_then_restarts() {
    let fixture = Fixture::new(3);
    let original = fixture.save("dsh");
    let server = fixture.serve().await;
    let idle = ok(server.client.post(server.url("sync/cancel"))).await;
    assert_eq!(idle, json!({"run_id":null, "cancelled":false}));
    let mut previous = Value::Null;
    for i in 0..12 {
        let stage = [Stage::Discovery, Stage::Scanned, Stage::Parsing][i % 3];
        let (entered, release) = fixture.probe.pause(stage);
        let run = server.sync().await;
        timeout(WAIT, entered).await.unwrap().unwrap();
        assert_eq!(run["started"], true);
        assert_eq!(run["run_seq"], i + 1);
        assert_ne!(run["run_id"], previous);
        if !previous.is_null() {
            assert_eq!(server.cancel(&previous).await["cancelled"], false);
        }
        previous = run["run_id"].clone();
        let mut cancels = JoinSet::new();
        for _ in 0..8 {
            let request = server.post("sync/cancel", json!({"run_id":previous}));
            cancels.spawn(ok(request));
        }
        let mut accepted = 0;
        while let Some(result) = cancels.join_next().await {
            let response = result.unwrap();
            assert_eq!(response["run_id"], previous);
            accepted += usize::from(response["cancelled"].as_bool().unwrap());
        }
        assert_eq!(accepted, 1);
        let contender = server.sync().await;
        assert_eq!(contender["started"], false);
        assert_eq!(contender["run_id"], previous);
        assert_eq!(fixture.config_bytes(), original);
        release.send(Action::Resume).unwrap();
        let end = server.terminal(&run, "error").await;
        assert!(end["last_error"].as_str().unwrap().contains("cancelled"));
        assert_eq!(end["consecutive_failures"], 0);
        assert_eq!(fixture.config_bytes(), original);
        assert!(!fixture.state.sessiongraph.index_path().exists());
        assert_eq!(fixture.scans(), i + 1);
    }
    let run = server.sync().await;
    assert_eq!(run["run_seq"], 13);
    let done = server.terminal(&run, "done").await;
    assert!(done["last_error"].is_null());
    assert_eq!(done["progress"]["report"]["sessions"], 3);
    assert_eq!(
        fixture
            .state
            .load_sessiongraph_user_config()
            .enabled_sources,
        [SOURCE]
    );
}

#[tokio::test]
async fn cancellation_racing_completion_agrees_with_terminal_and_config() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    for seq in 1..=8 {
        let original = fixture.save("dsh");
        let (entered, release) = fixture.probe.pause(Stage::Parsing);
        let run = server.sync().await;
        timeout(WAIT, entered).await.unwrap().unwrap();
        assert_eq!(run["run_seq"], seq);
        let (result, ()) = tokio::join!(server.cancel(&run["run_id"]), async {
            release.send(Action::Resume).unwrap();
        });
        if result["cancelled"].as_bool().unwrap() {
            assert_eq!(result["run_id"], run["run_id"]);
            let end = server.terminal(&run, "error").await;
            assert!(end["last_error"].as_str().unwrap().contains("cancelled"));
            assert_eq!(fixture.config_bytes(), original);
        } else {
            server.terminal(&run, "done").await;
            assert_eq!(
                fixture
                    .state
                    .load_sessiongraph_user_config()
                    .enabled_sources,
                [SOURCE]
            );
        }
        assert_eq!(server.cancel(&run["run_id"]).await["cancelled"], false);
    }
    assert_eq!(fixture.scans(), 8);
}

#[tokio::test]
async fn cancellation_after_writing_begins_preserves_a_complete_readable_index() {
    const SESSIONS: usize = 64;
    let fixture = Fixture::new(SESSIONS);
    let server = fixture.serve().await;
    let mut rx = fixture.state.ui_tx.subscribe();
    let (entered, release) = fixture.probe.pause(Stage::Parsing);
    let run = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    let request = server.post("sync/cancel", json!({"run_id":run["run_id"]}));
    release.send(Action::Resume).unwrap();
    loop {
        let event = progress(&mut rx).await;
        assert_eq!(event.run_id, run["run_id"]);
        assert!(!matches!(event.phase.as_str(), "done" | "error"));
        if event.phase == "writing" {
            break;
        }
    }
    // The write boundary closes cancellation. The HTTP round trip may also
    // race the final commit, in which case there is no longer an active ID.
    let reply = ok(request).await;
    assert_eq!(reply["cancelled"], false);
    assert!(reply["run_id"].is_null() || reply["run_id"] == run["run_id"]);
    let committed = server.terminal(&run, "done").await;
    assert_eq!(committed["progress"]["report"]["sessions"], SESSIONS);
    assert!(fixture.state.sessiongraph.index_path().is_file());
    assert_eq!(
        fixture
            .state
            .load_sessiongraph_user_config()
            .enabled_sources,
        [SOURCE]
    );

    for seq in [1, 2] {
        if seq == 2 {
            let retry = server.sync().await;
            assert_eq!(retry["started"], true);
            assert_eq!(retry["run_seq"], seq);
            assert_ne!(retry["run_id"], run["run_id"]);
            server.terminal(&retry, "done").await;
        }
        let status = ok(server.client.get(server.url("status"))).await;
        assert_eq!(status["indexed"], true);
        for offset in [0, 1, SESSIONS] {
            let result = ok(server.post(
                "query",
                json!({
                    "operation":"search","query":"scheduler","node":"local",
                    "source":SOURCE, "limit":200, "offset":offset, "dedupe_by_session":true
                }),
            ))
            .await;
            assert_eq!(
                result["hits"].as_array().unwrap().len(),
                SESSIONS - offset,
                "generation {seq}, offset {offset}"
            );
        }
    }
    assert_eq!(fixture.scans(), 2);
}

#[tokio::test]
async fn background_failure_backs_off_and_manual_run_recovers() {
    let fixture = Fixture::new(2);
    let original = fixture.save(SOURCE);
    let server = fixture.serve().await;
    let (entered, release) = fixture.probe.pause(Stage::Discovery);
    let mut rx = fixture.state.ui_tx.subscribe();
    for _ in 0..16 {
        fixture
            .state
            .schedule_background_index_with_delay(Duration::ZERO);
    }
    timeout(WAIT, entered).await.unwrap().unwrap();
    let joined = server.sync().await;
    assert_eq!(joined["started"], false);
    let query = ok(server.post("query", json!({"operation":"index"}))).await;
    assert_eq!(query["run_id"], joined["run_id"]);
    assert_eq!(query["started"], false);
    release.send(Action::Panic).unwrap();
    let failed = server.terminal(&joined, "error").await;
    assert!(failed["last_error"].as_str().unwrap().contains("panicked"));
    assert_eq!(failed["consecutive_failures"], 1);
    loop {
        let p = progress(&mut rx).await;
        assert_eq!(p.run_id, joined["run_id"]);
        if p.phase == "error" {
            assert_eq!(p.error.unwrap(), failed["last_error"]);
            break;
        }
    }
    fixture
        .state
        .schedule_background_index_with_delay(Duration::ZERO);
    // On this single-thread runtime the HTTP round trip lets the scheduled
    // task run. A retry inside the backoff window must not claim a generation.
    assert_eq!(server.status().await["run_seq"], 1);
    assert_eq!(fixture.scans(), 1);
    assert_eq!(fixture.config_bytes(), original);
    let (entered, release) = fixture.probe.pause(Stage::Scanned);
    let manual = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    assert_eq!(manual["run_seq"], 2);
    assert_eq!(manual["started"], true);
    release.send(Action::Resume).unwrap();
    let done = server.terminal(&manual, "done").await;
    assert_eq!(done["consecutive_failures"], 0);
    assert!(done["last_error"].is_null());
}

#[test]
fn runtime_shutdown_drops_consumer_without_committing_staged_setup() {
    // Destroy the consumer runtime while the blocking worker owns the guard.
    // A second runtime observes that same HubState, without a private task handle.
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let first = runtime();
    let fixture = first.block_on(async { Fixture::new(1) });
    let original = fixture.save("dsh");
    let mut rx = fixture.state.ui_tx.subscribe();
    let (entered, release) = fixture.probe.pause(Stage::Scanned);
    let id = first.block_on(async {
        let id = fixture
            .state
            .start_sessiongraph_sync(SessionGraphSyncRequest {
                sources: vec![SOURCE.into()],
                force: true,
                save_setup: true,
            })
            .unwrap();
        timeout(WAIT, entered).await.unwrap().unwrap();
        id
    });
    first.shutdown_background();
    assert_eq!(fixture.config_bytes(), original);
    release.send(Action::Resume).unwrap();
    runtime().block_on(async {
        loop {
            let p = progress(&mut rx).await;
            assert_eq!(p.run_id, id);
            assert_ne!(p.phase, "done");
            if p.phase == "error" {
                assert!(p.error.unwrap().contains("stopped unexpectedly"));
                break;
            }
        }
        let server = fixture.serve().await;
        let snapshot = server.status().await;
        assert_eq!(snapshot["syncing"], false);
        assert_eq!(snapshot["consecutive_failures"], 1);
        assert_eq!(snapshot["progress"]["error"], snapshot["last_error"]);
        assert_eq!(fixture.config_bytes(), original);
        assert!(!fixture.state.sessiongraph.index_path().exists());
        let next = server.sync().await;
        assert_eq!(next["run_seq"], 2);
        server.terminal(&next, "done").await;
    });
}

#[tokio::test]
async fn numeric_bounds_are_validated_before_operation_dispatch() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    for operation in ["search", "session", "timeline", "recall", "index"] {
        for limit in [0, 201] {
            let response = server
                .post("query", json!({"operation":operation, "limit":limit}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            // Reject at the shared limit check, not for missing operation-specific fields.
            let body = response.json::<Value>().await.unwrap();
            assert!(body["error"].as_str().unwrap().contains("limit"), "{body}");
        }
    }
    for field in ["limit", "offset", "max_chars", "maxChars"] {
        for value in [json!(-1), json!(1.5), json!(1.0), json!("1")] {
            rejected(
                server.post("query", json!({"operation":"status", (field):value})),
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
    }
    for offset in [0, 1] {
        ok(server.post(
            "query",
            json!({"operation":"status","limit":1,"offset":offset}),
        ))
        .await;
    }
    assert_eq!(fixture.scans(), 0);
    assert_eq!(server.status().await["run_seq"], 0);
}

#[tokio::test]
async fn bounds_apply_before_dispatch_and_sources_are_normalized() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    for suffix in ["", "?node=", "?node=%20", "?node=local"] {
        let result = ok(server.client.get(server.url(&format!("status{suffix}")))).await;
        assert_eq!(result["nodeId"], "local");
        assert_eq!(result["indexed"], false);
    }
    for body in [
        json!({"operation":"status", "query":"a".repeat(4096), "limit":200, "maxChars":200000}),
        json!({"operation":"status", "query":"é".repeat(2048), "max_chars":1, "limit":1}),
        json!({"operation":"status", "query":"x ".repeat(48), "kinds":vec!["user";32]}),
        json!({"operation":"status", "sources":vec![" antigravity ";32]}),
    ] {
        assert_eq!(ok(server.post("query", body)).await["nodeId"], "local");
    }
    for query in ["a".repeat(4097), "é".repeat(2049)] {
        rejected(
            server.post("query", json!({"operation":"status", "query":query})),
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
    }
    for body in [
        json!({"query":"x ".repeat(49)}),
        json!({"query":"中".repeat(50)}),
        json!({"operation":"status","limit":0}),
        json!({"limit":201}),
        json!({"limit":-1}),
        json!({"limit":"1"}),
        json!({"maxChars":0}),
        json!({"max_chars":200001}),
        json!({"kinds":vec!["user";33]}),
        json!({"source":SOURCE,"sources":[SOURCE]}),
        json!({"sources":[SOURCE,"dsh"]}),
        json!({"operation":"index","sources":vec![SOURCE;33]}),
        json!({"operation":"index","node":"elsewhere","source":SOURCE}),
        json!({"operation":"index","source":"unknown"}),
        json!({"sources":["unknown"]}),
    ] {
        rejected(server.post("query", body), StatusCode::BAD_REQUEST).await;
    }
    for body in [
        json!({"sources":vec![SOURCE;33]}),
        json!({"sources":[SOURCE,"unknown"]}),
        json!({"sources":["  "]}),
        json!({"sources":[]}),
        json!({"sources":SOURCE}),
        json!({"sources":[SOURCE],"saveSetup":"yes"}),
        json!({"sources":[SOURCE],"extra":1}),
    ] {
        rejected(server.post("sync", body), StatusCode::BAD_REQUEST).await;
    }
    for route in ["sync", "query", "sync/cancel"] {
        rejected(
            server
                .client
                .post(server.url(route))
                .header("content-type", "application/json")
                .body("{"),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert_eq!(server.status().await["run_seq"], 0);
    assert!(!fixture.state.sessiongraph_config_path.exists());
    let mut sources = vec![" antigravity "; 32];
    sources[1] = SOURCE;
    let run = ok(server.post("sync", json!({"sources":sources}))).await;
    server.terminal(&run, "done").await;
    assert_eq!(fixture.scans(), 1);
    assert_eq!(
        fixture
            .state
            .load_sessiongraph_user_config()
            .enabled_sources,
        [SOURCE]
    );
}

#[tokio::test]
async fn peer_read_only_and_loopback_requires_transport_identity() {
    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    let peer = |r: RequestBuilder| r.header("x-flock-peer", "peer-label-only");
    for route in ["status", "sync-status", "setup"] {
        ok(peer(server.client.get(server.url(route)))).await;
    }
    for request in [
        server.post("sync", json!({"sources":[SOURCE]})),
        server.client.post(server.url("sync/cancel")),
        server.client.get(server.url("discover")),
        server.post("query", json!({"operation":" Index "})),
        server.post("query", json!({"operation":"session","mode":" RaW "})),
        server.post("query", json!({"operation":"event"})),
        server.post("query", json!({"operation":"delete"})),
        server.post("query", json!({"operation":"unclassified"})),
        server.client.get(format!("http://{}/ws/ui", server.addr)),
    ] {
        rejected(peer(request), StatusCode::FORBIDDEN).await;
    }
    let remote: SocketAddr = "192.0.2.1:1234".parse().unwrap();
    let spoofed = Server::start(
        build_router(fixture.state.clone()).layer(axum::Extension(ConnectInfo(remote))),
    )
    .await;
    let missing = Server::start(build_router(fixture.state.clone()).layer(
        axum::middleware::from_fn(
            |mut request: axum::extract::Request, next: axum::middleware::Next| async move {
                request.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
                next.run(request).await
            },
        ),
    ))
    .await;
    for target in [&spoofed, &missing] {
        for request in [
            target.client.get(target.url("status")),
            target.post("sync", json!({"sources":[SOURCE]})),
            target.client.post(target.url("sync/cancel")),
            target.post("query", json!({"operation":"index"})),
        ] {
            rejected(request.header("host", "127.0.0.1"), StatusCode::FORBIDDEN).await;
        }
    }
    assert_eq!(server.status().await["run_seq"], 0);
    assert_eq!(fixture.scans(), 0);
}

#[tokio::test]
async fn duplicate_host_headers_are_rejected_even_on_loopback() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let fixture = Fixture::new(1);
    let server = fixture.serve().await;
    // Regression: the middleware trusted the first Host and returned 200.
    // Use the wire format to avoid HTTP client header replacement or folding.
    for second in ["localhost", "127.0.0.1", "example.invalid"] {
        let mut stream = TcpStream::connect(server.addr).await.unwrap();
        let request = format!(
            "GET /api/v1/sessiongraph/status HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: {second}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut status = String::new();
        timeout(WAIT, BufReader::new(stream).read_line(&mut status))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.split_whitespace().nth(1), Some("400"), "{status}");
    }
}

type UiSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn frame(ws: &mut UiSocket, kind: &str) -> Value {
    let message = timeout(WAIT, ws.next())
        .await
        .expect("missing UI frame")
        .unwrap()
        .unwrap();
    let frame: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
    assert_eq!(frame["type"], kind);
    frame["payload"].clone()
}

fn assert_snapshot(snapshot: &Value, status: &Value) {
    for key in ["run_seq", "syncing", "progress"] {
        assert_eq!(snapshot[key], status[key], "{key}");
    }
}

async fn connect(server: &Server) -> UiSocket {
    let (mut ws, _) = timeout(WAIT, connect_async(format!("ws://{}/ws/ui", server.addr)))
        .await
        .unwrap()
        .unwrap();
    let initial = frame(&mut ws, "snapshot").await;
    let status = server.status().await;
    assert_snapshot(&initial, &status);
    if !initial["progress"].is_null() {
        assert_eq!(
            frame(&mut ws, "session_graph_progress").await,
            initial["progress"]
        );
    }
    ws
}

fn assert_advances(old: &Value, new: &Value) {
    let rank = |p: &Value| match p["phase"].as_str().unwrap() {
        "discovering" => 0,
        "parsing" => 1,
        "writing" => 2,
        "done" | "error" => 3,
        phase => panic!("unexpected phase {phase}"),
    };
    assert_ne!(old, new);
    assert_eq!(old["run_id"], new["run_id"]);
    assert!(rank(old) < 3 && rank(new) >= rank(old));
    let count = |p: &Value| p["processed_sessions"].as_u64().unwrap();
    assert!(count(new) >= count(old));
    if rank(old) == rank(new) {
        match rank(new) {
            0 => assert!(new["total_sessions"].as_u64() >= old["total_sessions"].as_u64()),
            1 => assert!(count(new) > count(old)),
            2 => assert!(new["phase_progress"].as_u64() >= old["phase_progress"].as_u64()),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn real_progress_is_ordered_across_channel_capacity_and_ws_coalescing() {
    let fixture = Fixture::new(192);
    let server = fixture.serve().await;
    let mut ws = connect(&server).await;
    let mut rx = fixture.state.ui_tx.subscribe();
    let (entered, release) = fixture.probe.pause(Stage::Discovery);
    let run = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    let mut wire = frame(&mut ws, "session_graph_progress").await;
    assert_eq!(wire["run_id"], run["run_id"]);
    assert_eq!(wire["phase"], "discovering");
    release.send(Action::Resume).unwrap();
    let mut direct = serde_json::to_value(progress(&mut rx).await).unwrap();
    assert_eq!(direct["run_id"], run["run_id"]);
    let mut parsed = 0;
    let mut writing = false;
    while direct["phase"] != "done" {
        let next = serde_json::to_value(progress(&mut rx).await).unwrap();
        assert_advances(&direct, &next);
        assert_ne!(next["phase"], "error");
        parsed += usize::from(next["phase"] == "parsing");
        writing |= next["phase"] == "writing";
        direct = next;
    }
    assert!(writing);
    assert!(parsed > 32, "only {parsed} parsing events");
    let done = server.terminal(&run, "done").await;
    assert_eq!(done["progress"]["report"]["sessions"], 192);
    assert_eq!(direct, done["progress"]);
    while wire["phase"] != "done" {
        let next = frame(&mut ws, "session_graph_progress").await;
        assert_advances(&wire, &next);
        wire = next;
    }
    assert_eq!(wire, direct);
}

async fn terminal_event(
    rx: &mut broadcast::Receiver<WsUiEvent>,
    run: &Value,
    phase: &str,
) -> WsUiEvent {
    loop {
        let event = progress(rx).await;
        assert_eq!(event.run_id, run["run_id"]);
        if matches!(event.phase.as_str(), "done" | "error") {
            assert_eq!(event.phase, phase);
            return WsUiEvent::SessionGraphProgress(event);
        }
    }
}

#[tokio::test]
async fn lag_reconnect_and_late_progress_respect_the_authoritative_generation() {
    let fixture = Fixture::new(2);
    let server = fixture.serve().await;
    let mut rx = fixture.state.ui_tx.subscribe();
    let completed = server.sync().await;
    let old_done = terminal_event(&mut rx, &completed, "done").await;
    let original = fixture.save("dsh");
    let (entered, release) = fixture.probe.pause(Stage::Discovery);
    let first = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    let stale = WsUiEvent::SessionGraphProgress(scanning(&mut rx, &first["run_id"]).await);
    let ws = connect(&server).await;
    drop(ws);
    assert_eq!(server.cancel(&first["run_id"]).await["cancelled"], true);
    release.send(Action::Resume).unwrap();
    server.terminal(&first, "error").await;
    let old_error = terminal_event(&mut rx, &first, "error").await;
    assert_eq!(fixture.config_bytes(), original);
    let mut ws = connect(&server).await;
    let (entered, release) = fixture.probe.pause(Stage::Discovery);
    let next = server.sync().await;
    timeout(WAIT, entered).await.unwrap().unwrap();
    let late = scanning(&mut rx, &next["run_id"]).await;
    let mut current = frame(&mut ws, "session_graph_progress").await;
    while current["current_source"] != SOURCE {
        let update = frame(&mut ws, "session_graph_progress").await;
        assert_advances(&current, &update);
        current = update;
    }
    assert_ne!(current["run_id"], first["run_id"]);
    assert_eq!(current["run_id"], next["run_id"]);
    assert_eq!(current["phase"], "discovering");

    // No yield on this current-thread runtime: overflow the real 512-slot
    // broadcast receiver before its next poll. A marker fences queued events.
    drop(rx);
    for event in [&stale, &old_done, &old_error] {
        for _ in 0..1024 {
            fixture.state.broadcast_ui(event.clone());
        }
        fixture.state.broadcast_ui(WsUiEvent::FederationUpdated);
        let recovered = frame(&mut ws, "snapshot").await;
        assert_snapshot(&recovered, &server.status().await);
        assert_eq!(recovered["run_seq"], 3);
        assert_eq!(recovered["syncing"], true);
        assert_eq!(recovered["progress"], current);
        frame(&mut ws, "federation_updated").await;
    }
    release.send(Action::Resume).unwrap();
    let done = server.terminal(&next, "done").await;
    let mut last = current;
    while last["phase"] != "done" {
        let p = frame(&mut ws, "session_graph_progress").await;
        assert_advances(&last, &p);
        last = p;
    }
    assert_eq!(last, done["progress"]);
    fixture
        .state
        .broadcast_ui(WsUiEvent::SessionGraphProgress(late));
    fixture.state.broadcast_ui(stale);
    fixture.state.broadcast_ui(WsUiEvent::FederationUpdated);
    frame(&mut ws, "federation_updated").await;
    drop(ws);
    assert_eq!(server.status().await, done);
    let _reconnected = connect(&server).await;
}

// Scanner entry can precede the async consumer publishing its scanning event.
async fn scanning(
    rx: &mut broadcast::Receiver<WsUiEvent>,
    id: &Value,
) -> SessionGraphProgressPayload {
    loop {
        let p = progress(rx).await;
        if p.run_id == *id && p.current_source.as_deref() == Some(SOURCE) {
            return p;
        }
    }
}

mod queue_inbox {
    use flock_core::{
        ChatMessage, DeliveryStatus, DispatchPreference, SendMessageRequest, SessionStrategy,
        TargetRoute,
    };
    use flock_hub::{
        HubState,
        inbox::ack_consumed_room_deliveries,
        queue::{run_queue_tick, validate_and_enqueue},
    };
    use flock_store::FlockStore;
    use std::sync::Arc;
    use tokio::time::timeout;

    const PEER: &str = "queue-reader";
    const ROOM: &str = "room-one";

    fn fixture() -> Arc<HubState> {
        let store = FlockStore::open_in_memory().unwrap();
        let state = HubState::new(store);
        let peer = flock_core::PeerProfile {
            id: PEER.into(),
            display_name: PEER.into(),
            aliases: Vec::new(),
            harness_kind: flock_core::HarnessKind::ChatGpt,
            capabilities: Vec::new(),
            description: String::new(),
            endpoint: flock_core::PeerEndpoint::Local,
            permissions: flock_core::PeerPermissions {
                dispatch_preference: DispatchPreference::CliOnly,
                debounce_ms: 0,
                ..Default::default()
            },
        };
        state.store.upsert_peer(&peer).unwrap();
        state.store.ensure_room(Some(ROOM), Some("Inbox")).unwrap();
        state
    }

    fn request(session: &str) -> SendMessageRequest {
        SendMessageRequest {
            from_peer: None,
            from_session: None,
            room_id: Some(ROOM.into()),
            room_title: None,
            targets: vec![TargetRoute {
                model: None,
                peer_id: PEER.into(),
                session_strategy: SessionStrategy::Existing {
                    session_id: session.into(),
                    fallback_to_new: false,
                },
            }],
            content: "hello".into(),
            reply_to: None,
            attachments: None,
        }
    }

    fn message(i: usize) -> ChatMessage {
        ChatMessage {
            id: format!("m-{i:05}"),
            from_peer: "human".into(),
            room_id: ROOM.into(),
            from_session: None,
            content: format!("message {i}"),
            reply_to: None,
            hop_count: 0,
            attachments: Vec::new(),
            created_at: 1000,
            token_usage: None,
        }
    }

    #[tokio::test]
    async fn room_wait_is_not_an_ack_and_cancelled_waits_are_recoverable() {
        let state = fixture();
        state.store.insert_message(&message(0)).unwrap();
        let inbox = &state.hub_inbox;
        let mut wait = Box::pin(inbox.wait_room_messages(
            &state.store,
            ROOM,
            Some(PEER),
            Some("receiver"),
            Some("m-00000"),
            20,
        ));
        assert!(futures_util::poll!(&mut wait).is_pending());
        assert!(inbox.has_room_peer_waiter(ROOM, PEER, Some("receiver")));
        let sent = validate_and_enqueue(&state, request("receiver"))
            .await
            .unwrap();
        let delivery = &sent.deliveries[0];
        assert_eq!(delivery.status, DeliveryStatus::Queued);
        run_queue_tick(&state).await.unwrap();
        assert_eq!(
            state
                .store
                .get_delivery(&delivery.id)
                .unwrap()
                .unwrap()
                .status,
            DeliveryStatus::Queued
        );
        drop(wait);
        assert!(!inbox.has_room_peer_waiter(ROOM, PEER, Some("receiver")));
        let result = inbox
            .wait_room_messages(
                &state.store,
                ROOM,
                Some(PEER),
                Some("receiver"),
                Some("m-00000"),
                1,
            )
            .await
            .unwrap();
        assert_eq!(result.messages.len(), 1);
        assert_eq!(result.messages[0].id, sent.message_id);
        // The waiter guard is gone but the caller has not yet sent its ACK.
        assert!(!inbox.has_room_waiter(ROOM));
        assert!(run_queue_tick(&state).await.unwrap().is_some());
        assert_eq!(
            state
                .store
                .get_delivery(&delivery.id)
                .unwrap()
                .unwrap()
                .status,
            DeliveryStatus::Queued
        );
        for _ in 0..2 {
            ack_consumed_room_deliveries(
                &state,
                PEER,
                Some("receiver"),
                ROOM,
                std::slice::from_ref(&sent.message_id),
            )
            .await;
        }
        assert_eq!(
            state
                .store
                .get_delivery(&delivery.id)
                .unwrap()
                .unwrap()
                .status,
            DeliveryStatus::Delivered
        );
    }

    #[tokio::test]
    async fn room_pages_same_timestamp_and_out_of_order_ids_without_gaps() {
        let state = fixture();
        for i in (0..402).rev() {
            state.store.insert_message(&message(i)).unwrap();
        }
        let rows = state.store.list_room_messages(ROOM, 500).unwrap();
        let mut anchor = rows[0].id.clone();
        let mut seen = Vec::new();
        for count in [200, 200, 1] {
            let page = state
                .hub_inbox
                .wait_room_messages(
                    &state.store,
                    ROOM,
                    Some(PEER),
                    Some("reader"),
                    Some(&anchor),
                    1,
                )
                .await
                .unwrap();
            assert!(!page.timed_out);
            assert_eq!(page.messages.len(), count);
            anchor = page.messages.last().unwrap().id.clone();
            seen.extend(page.messages.into_iter().map(|m| m.id));
        }
        assert_eq!(
            seen,
            rows[1..].iter().map(|m| m.id.clone()).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn cursor_rejects_other_room_unknown_and_oversized_windows() {
        let state = fixture();
        state.store.ensure_room(Some("other"), None).unwrap();
        let mut other = message(8000);
        other.room_id = "other".into();
        state.store.insert_message(&other).unwrap();
        for cursor in [other.id.as_str(), "unknown"] {
            assert!(
                state
                    .hub_inbox
                    .wait_room_messages(&state.store, ROOM, None, None, Some(cursor), 1,)
                    .await
                    .is_err()
            );
        }
        for i in 0..3200 {
            let mut row = message(i);
            row.created_at += i as i64;
            state.store.insert_message(&row).unwrap();
        }
        let read = || {
            state
                .hub_inbox
                .wait_room_messages(&state.store, ROOM, None, None, Some("m-00000"), 1)
        };
        assert_eq!(read().await.unwrap().messages.len(), 200);
        let mut last = message(3200);
        last.created_at += 3200;
        state.store.insert_message(&last).unwrap();
        assert!(read().await.unwrap_err().to_string().contains("scan limit"));
        assert!(!state.hub_inbox.has_room_waiter(ROOM));
    }

    #[tokio::test]
    async fn room_broadcast_wakes_matching_sessions_and_cleans_cancelled_waiters() {
        let state = fixture();
        let inbox = &state.hub_inbox;
        let poll = |sid| {
            Box::pin(inbox.wait_room_messages(
                &state.store,
                ROOM,
                Some(PEER),
                Some(sid),
                None,
                u64::MAX,
            ))
        };
        let mut readers: Vec<_> = (0..64).map(|_| poll("receiver")).collect();
        let mut other = poll("other");
        for wait in readers.iter_mut().chain(std::iter::once(&mut other)) {
            assert!(futures_util::poll!(wait).is_pending());
        }
        // A parked reader must not own the notification registry or prevent
        // a publisher from waking the rest, even with no further reader polls.
        assert!(inbox.has_room_peer_waiter(ROOM, PEER, Some("other")));
        let sent = timeout(
            super::WAIT,
            validate_and_enqueue(&state, request("receiver")),
        )
        .await
        .expect("publisher blocked on idle readers")
        .unwrap();
        let mut pages = Vec::new();
        for reader in readers {
            let result = timeout(super::WAIT, reader).await.unwrap().unwrap();
            assert_eq!(result.messages.len(), 1);
            assert_eq!(result.messages[0].id, sent.message_id);
            pages.push(result);
        }
        assert!(futures_util::poll!(&mut other).is_pending());
        assert!(!inbox.has_room_peer_waiter(ROOM, PEER, Some("receiver")));
        drop(other);
        assert!(!inbox.has_room_waiter(ROOM));

        // All 64 observed the same offer. Exactly one of their ACKs owns it.
        let claims = futures_util::future::join_all(pages.into_iter().map(|mut page| {
            let state = &state;
            async move {
                page.acknowledge(state, flock_core::MAIN_CHANNEL_ID, Some("receiver"))
                    .await;
                page.formatted(&state.store)[0]["claimed_now"]
                    .as_bool()
                    .unwrap()
            }
        }))
        .await;
        assert_eq!(claims.iter().filter(|won| **won).count(), 1);
        let receipt = state
            .store
            .get_delivery(&sent.deliveries[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(receipt.status, DeliveryStatus::Delivered);
        assert_eq!(receipt.target_session.as_deref(), Some("receiver"));
    }

    #[tokio::test]
    async fn peer_wait_deduplicates_pending_ids_and_cleans_up_on_drop_and_timeout() {
        let state = fixture();
        let inbox = &state.hub_inbox;
        let mut wait = Box::pin(inbox.wait_peer_inbox(PEER, u64::MAX));
        assert!(futures_util::poll!(&mut wait).is_pending());
        assert!(inbox.has_peer_waiter(PEER));
        drop(wait);
        assert!(!inbox.has_peer_waiter(PEER));
        inbox
            .push_peer_messages(PEER, vec![message(1), message(1), message(2)])
            .await;
        let result = inbox.wait_peer_inbox(PEER, 1).await;
        assert_eq!(result.messages.len(), 2);
        let expired = inbox.wait_peer_inbox(PEER, 0).await;
        assert!(expired.timed_out && expired.messages.is_empty());
        assert!(!inbox.has_peer_waiter(PEER));
    }

    #[test]
    fn retry_limit_includes_first_attempt_and_backoff_saturates() {
        use flock_hub::queue::retry_delay_ms;
        for limit in [0, 1] {
            assert_eq!(retry_delay_ms(1, limit, 500), None);
        }
        assert_eq!(retry_delay_ms(1, 3, 500), Some(500));
        assert_eq!(retry_delay_ms(2, 3, 500), Some(1000));
        assert_eq!(retry_delay_ms(3, 3, 500), None);
        assert_eq!(retry_delay_ms(2, 3, 40000), Some(60000));
        assert_eq!(retry_delay_ms(99, 100, u64::MAX), Some(60000));
    }
}
