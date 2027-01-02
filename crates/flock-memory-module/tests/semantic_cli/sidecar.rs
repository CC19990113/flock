//! Exercise the real authenticated sidecar on loopback with isolated Vault and history data.
use super::{cli, fixture, model};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::{Child, Command},
    time::{Instant, sleep, timeout},
};

const STATUS: &str = "memory/embedding/status";
const CONFIG: &str = "memory/embedding/config";
const BACKFILL: &str = "memory/embedding/backfill";
const VAULT: &str = "sessiongraph/vault";
const WAIT: Duration = Duration::from_secs(10);

struct Sidecar {
    child: Child,
    client: Client,
    port: u16,
}

impl Sidecar {
    async fn start(home: &Path, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_flock-memory"))
            .env_remove("FLOCK_MEMORY_DIR")
            .env_remove("FLOCK_SESSIONGRAPH_DB")
            .env("FLOCK_MODULE_TOKEN", "fixture")
            .arg("--flock-home")
            .arg(home)
            .args(args)
            .args(["serve", "--port", "0"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        timeout(WAIT, reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let ready: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(ready["type"], "ready");
        Self {
            child,
            client: Client::builder().timeout(WAIT).no_proxy().build().unwrap(),
            port: ready["port"].as_u64().unwrap().try_into().unwrap(),
        }
    }

    async fn request(&self, method: Method, path: &str, body: Value, expected: u16) -> Value {
        let url = format!("http://127.0.0.1:{}/api/v1/{path}", self.port);
        let mut req = self.client.request(method, url).bearer_auth("fixture");
        if !body.is_null() {
            req = req.json(&body);
        }
        let response = req.send().await.unwrap();
        let status = response.status();
        let value: Value = response.json().await.unwrap();
        assert_eq!(status, expected, "{path}: {value}");
        value
    }

    async fn get(&self, path: &str) -> Value {
        self.request(Method::GET, path, Value::Null, 200).await
    }

    async fn configure(&self, config: Value) -> Value {
        self.request(Method::PUT, CONFIG, config, 200).await
    }

    async fn backfill(&self, target: &str, expected: u16) -> Value {
        self.request(Method::POST, BACKFILL, json!({"target":target}), expected)
            .await
    }

    async fn wait_status(&self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let status = self.get(STATUS).await;
            if predicate(&status) {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "unexpected backfill status: {status}"
            );
            sleep(Duration::from_millis(25)).await;
        }
    }

    async fn shutdown(mut self) {
        drop(self.child.stdin.take());
        assert!(
            timeout(WAIT, self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}

fn idle(status: &Value) -> bool {
    status["vault"]["running"] == false && status["history"]["running"] == false
}

#[tokio::test]
async fn manual_backfill_rejects_duplicates_recovers_and_drains_both_layers() {
    let home = fixture();
    let db = rusqlite::Connection::open(home.path().join("sessiongraph.db")).unwrap();
    db.execute_batch(
        "WITH RECURSIVE entries(id) AS (VALUES(3) UNION ALL SELECT id+1 FROM entries WHERE id<19)
         INSERT INTO session_digest(id,source,session_id,chunk_idx,workspace,start_seq,
            end_seq,start_time,end_time,digest_text,vec_blob)
         SELECT id,'codex','extra'||id,0,'/one/app',1,2,3,4,'apple '||id,X'' FROM entries;",
    )
    .unwrap();
    drop(db);
    let api = Sidecar::start(home.path(), &[]).await;
    for i in 0..18 {
        api.request(Method::POST, VAULT, json!({
            "id": format!("tree-{i}"), "scope":"global", "type":"project", "content": format!("tree {i}")
        }), 200).await;
    }
    api.backfill("vault", 400).await;
    assert!(!home.path().join("memory/.embedding-v1.sqlite3").exists());

    // Hold a live model connection so the competing request cannot race a fast inference.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
    api.configure(json!({
        "provider":"http", "model":"org/model:small", "dimensions":2,
        "history_workspaces":["/one/app"], "endpoint":endpoint,
    }))
    .await;
    assert_eq!(api.backfill("all", 200).await["accepted"], true);
    let (stream, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
    let busy = api.get(STATUS).await;
    assert_eq!(busy["vault"]["running"], true);
    assert_eq!(busy["history"]["running"], true);
    api.backfill("vault", 409).await;
    drop(listener);
    drop(stream);
    let failed = api.wait_status(idle).await;
    assert!(failed["backfill_error"].is_string(), "{failed}");
    assert_eq!(failed["vault"]["embedded"], 0);

    let reset = api.configure(json!({"provider":"hash"})).await;
    assert!(reset["backfill_error"].is_null(), "{reset}");
    api.backfill("all", 200).await;
    let done = api.wait_status(idle).await;
    assert!(done["backfill_error"].is_null(), "{done}");
    for layer in ["vault", "history"] {
        assert_eq!(done[layer]["total"], 18);
        assert_eq!(done[layer]["embedded"], 18, "{done}");
        assert_eq!(done[layer]["pending"], 0);
    }

    // Reconfigure while the worker is asleep. The additional workspace should
    // become searchable without waiting for the next minute's scheduled pass.
    api.configure(json!({"background":true,"all_history_workspaces":true}))
        .await;
    let all = api
        .wait_status(|s| idle(s) && s["history"]["embedded"] == 19)
        .await;
    assert_eq!(all["history"]["workspaces_mode"], "all");
    assert_eq!(all["vault"]["embedded"], 18);
    api.shutdown().await;
}

#[tokio::test]
async fn changing_provider_during_manual_backfill_does_not_lose_the_background_wakeup() {
    let home = fixture();
    let api = Sidecar::start(home.path(), &[]).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1/embeddings", listener.local_addr().unwrap());
    api.configure(json!({
        "provider":"http", "model":"fixture", "dimensions":2,
        "history_workspaces":["/one/app"], "endpoint":endpoint,
    }))
    .await;
    api.backfill("history", 200).await;
    let (stream, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
    let started = Instant::now();
    let updated = api
        .configure(json!({
            "provider":"hash", "history_workspaces":["/two/app"], "background":true,
        }))
        .await;
    assert_eq!(updated["history"]["workspaces"], json!(["/two/app"]));
    // Keep the old HTTP socket open and unresponsive until the new pass commits.
    // Polling must complete well before the 25 second inference timeout.
    let done = api
        .wait_status(|s| idle(s) && s["history"]["embedded"] == 1)
        .await;
    assert!(started.elapsed() < WAIT);
    drop(stream);
    drop(listener);
    assert!(done["backfill_error"].is_null(), "{done}");
    let selected = api
        .get("sessiongraph/vault-search?query=orchard&workspace=%2Ftwo%2Fapp&history=true")
        .await;
    assert_eq!(selected["history"]["retrieval"], "hybrid");
    let excluded = api
        .get("sessiongraph/vault-search?query=orchard&workspace=%2Fone%2Fapp&history=true")
        .await;
    assert_eq!(excluded["history"]["retrieval"], "default");
    api.shutdown().await;
}

#[tokio::test]
async fn inference_requires_a_valid_query_and_vectors_in_the_requested_scope() {
    let home = fixture();
    let rx = model(home.path());
    let api = Sidecar::start(home.path(), &[]).await;
    api.configure(json!({"context_minimum_cosine":0.95,"all_history_workspaces":true}))
        .await;
    api.backfill("history", 200).await;
    let status = api.wait_status(idle).await;
    assert_eq!(status["history"]["embedded"], 2, "{status}");
    assert_eq!(rx.try_iter().flatten().count(), 2);

    // History alone must not turn an unrelated note search into model traffic.
    let plain = api.get("sessiongraph/vault-search?query=plain").await;
    let outside = api
        .get("sessiongraph/vault-search?query=outside&history=true&workspace=%2Fother")
        .await;
    let local = cli(home.path(), &["search", "local", "--workspace", "/one/app"]);
    for url in [
        "sessiongraph/vault-search?query=invalid&history=true",
        "sessiongraph/vault-search?query=invalid&limit=0",
        "sessiongraph/vault-search?query=invalid&agent=bad%2Fpath",
    ] {
        api.request(Method::GET, url, Value::Null, 400).await;
    }
    assert_eq!(
        rx.try_iter().flatten().collect::<Vec<_>>(),
        Vec::<String>::new()
    );
    assert_eq!(plain["retrieval"]["degraded_reason"], "no_cached_vectors");
    assert_eq!(outside["history"]["retrieval"], "default");
    assert_eq!(local["retrieval"], "lexical");
    let history = api
        .get("sessiongraph/vault-search?query=fruit&workspace=%2Fone%2Fapp&history=true")
        .await;
    assert_eq!(rx.try_recv().unwrap(), ["fruit"]);
    assert_eq!(history["history"]["retrieval"], "hybrid");
    assert_eq!(history["history"]["cards"][0]["sessionId"], "session1");
    assert_eq!(history["retrieval"]["mode"], "lexical_fallback");

    // Check the same boundary once a private workspace has Vault vectors.
    api.request(
        Method::POST,
        VAULT,
        json!({
            "id":"trees","scope":"workspace","workspace":"/one/app",
            "type":"project","content":"orchard"
        }),
        200,
    )
    .await;
    api.wait_status(|s| s["vault"]["embedded"] == 1).await;
    assert_eq!(rx.try_iter().flatten().count(), 1);
    let other = api
        .get("sessiongraph/vault-search?query=other&workspace=%2Ftwo%2Fapp")
        .await;
    assert_eq!(other["retrieval"]["mode"], "lexical_fallback");
    api.get("sessiongraph/context?query=other&workspace=%2Ftwo%2Fapp&adaptive=true")
        .await;
    api.request(
        Method::GET,
        "sessiongraph/context?query=invalid&adaptive=true&limit=201",
        Value::Null,
        400,
    )
    .await;
    let both = cli(
        home.path(),
        &["search", "fruit", "--workspace", "/one/app", "--history"],
    );
    assert_eq!(both["retrieval"], "hybrid");
    assert_eq!(both["history"]["retrieval"], "hybrid");
    assert_eq!(both["notes"][0]["id"], "trees");
    assert_eq!(rx.try_iter().flatten().collect::<Vec<_>>(), ["fruit"]);

    // Rebuilding only SessionGraph leaves a valid note vector. Sharing the
    // query embedding must not mislabel the stale history layer as hybrid.
    let db = rusqlite::Connection::open(home.path().join("sessiongraph.db")).unwrap();
    db.execute(
        "UPDATE session_digest SET digest_text='replaced' WHERE id=1",
        [],
    )
    .unwrap();
    let mixed = api
        .get("sessiongraph/vault-search?query=fruit&workspace=%2Fone%2Fapp&history=true")
        .await;
    assert_eq!(mixed["retrieval"]["mode"], "hybrid");
    assert_eq!(mixed["history"]["retrieval"], "default");
    assert_eq!(rx.try_iter().flatten().collect::<Vec<_>>(), ["fruit"]);

    // Both caches still have rows after an external edit to the note.
    let partition = flock_sessiongraph::vault::project_id("/one/app").unwrap();
    let path = home
        .path()
        .join("memory/workspaces")
        .join(partition)
        .join("project/trees.md");
    let original = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, original.replace("orchard", "new fruit")).unwrap();
    let stale = api
        .get("sessiongraph/vault-search?query=fruit&workspace=%2Fone%2Fapp&history=true")
        .await;
    assert_eq!(stale["notes"][0]["id"], "trees");
    assert_eq!(stale["retrieval"]["mode"], "lexical_fallback");
    assert_eq!(stale["history"]["retrieval"], "default");
    assert!(rx.try_recv().is_err());
    api.shutdown().await;
}

#[tokio::test]
async fn invalid_cached_vectors_stay_local_and_are_repaired_by_backfill() {
    let home = fixture();
    let rx = model(home.path());
    let api = Sidecar::start(home.path(), &[]).await;
    api.request(
        Method::POST,
        VAULT,
        json!({"id":"trees","scope":"global","type":"project","content":"orchard"}),
        200,
    )
    .await;
    api.wait_status(|s| s["vault"]["embedded"] == 1).await;
    api.backfill("history", 200).await;
    api.wait_status(|s| idle(s) && s["history"]["embedded"] == 1).await;
    assert_eq!(rx.try_iter().flatten().count(), 2);
    let search = "sessiongraph/vault-search?query=orchard&workspace=%2Fone%2Fapp&history=true";
    let cache = rusqlite::Connection::open(home.path().join("memory/.embedding-v1.sqlite3")).unwrap();
    for damage in ["UPDATE vector SET blob=X'01'", "UPDATE vector SET norm=0"] {
        assert_eq!(cache.execute(damage, []).unwrap(), 2);
        let results = api.get(search).await;
        assert_eq!(results["notes"][0]["id"], "trees");
        assert_eq!(results["retrieval"]["degraded_reason"], "no_cached_vectors");
        assert_eq!(results["history"]["retrieval"], "default");
        assert!(rx.try_recv().is_err(), "no usable vector to compare with");
        let status = api.get(STATUS).await;
        for layer in ["vault", "history"] {
            assert_eq!(status[layer]["pending"], 1, "{status}");
        }
        api.backfill("all", 200).await;
        let done = api.wait_status(idle).await;
        for layer in ["vault", "history"] {
            assert_eq!(done[layer]["embedded"], 1, "{done}");
        }
        assert_eq!(rx.try_iter().flatten().count(), 2);
        let results = api.get(search).await;
        assert_eq!(results["retrieval"]["mode"], "hybrid");
        assert_eq!(results["history"]["retrieval"], "hybrid");
        assert_eq!(rx.try_iter().flatten().collect::<Vec<_>>(), ["orchard"]);
    }
    api.shutdown().await;
}

#[tokio::test]
async fn search_and_context_share_scope_without_implicitly_injecting_history() {
    let home = fixture();
    let api = Sidecar::start(home.path(), &[]).await;
    for (id, ws, text, draft) in [
        ("shared-id", "/one/app", "orchard apple", false),
        ("shared-id", "/two/app", "orchard pear", false),
        ("extra", "/one/app", "another result", false),
        ("pending", "/one/app", "orchard draft", true),
    ] {
        api.request(
            Method::POST,
            VAULT,
            json!({
                "id": id, "scope":"workspace", "workspace":ws, "type":"project",
                "content":text, "draft":draft,
            }),
            200,
        )
        .await;
    }
    let rx = model(home.path());
    let configured = api
        .configure(json!({"minimum_cosine":1.0,"context_minimum_cosine":1.0}))
        .await;
    assert_eq!(configured["effective_provider"], "http");
    assert_eq!(configured["context_minimum_cosine"], 1.0);
    api.backfill("all", 200).await;
    let done = api.wait_status(idle).await;
    assert_eq!(done["vault"]["embedded"], 3, "{done}");
    assert_eq!(done["history"]["embedded"], 1);
    let inputs = rx.try_iter().flatten().collect::<Vec<_>>();
    assert_eq!(inputs.len(), 4);
    assert!(
        inputs
            .iter()
            .all(|s| !s.contains("draft") && !s.contains("excluded"))
    );

    let search =
        "sessiongraph/vault-search?query=orchard&workspace=%2Fone%2Fapp&history=true&limit=1";
    let rest = api.get(search).await;
    assert_eq!(rest["retrieval"]["mode"], "hybrid");
    assert_eq!(rest["retrieval"]["provider"], "http");
    assert_eq!(rest["total"], 2);
    assert_eq!(rest["truncated"], true);
    assert_eq!(rest["notes"].as_array().unwrap().len(), 1);
    let note = &rest["notes"][0];
    assert_eq!(note["id"], "shared-id");
    assert_eq!(
        note["workspace"],
        flock_sessiongraph::vault::project_id("/one/app").unwrap()
    );
    assert_eq!(note["score_breakdown"]["lexical_rank"], 1);
    assert_eq!(note["score_breakdown"]["semantic_score"], 1.0);
    assert!(note["score_breakdown"]["rrf_score"].as_f64().unwrap() > 0.);
    assert_eq!(rest["history"]["retrieval"], "hybrid");
    assert_eq!(rest["history"]["cards"][0]["sessionId"], "session1");
    let local = cli(
        home.path(),
        &[
            "search",
            "orchard",
            "--workspace",
            "/one/app",
            "--history",
            "--limit",
            "1",
        ],
    );
    assert_eq!(local["retrieval_meta"], rest["retrieval"]);
    for field in ["notes", "total", "truncated", "history"] {
        assert_eq!(local[field], rest[field], "disagreement on {field}");
    }
    let other = api
        .get("sessiongraph/vault-search?query=orchard&workspace=%2Ftwo%2Fapp&history=true")
        .await;
    assert_eq!(other["total"], 1);
    assert_ne!(other["notes"][0]["workspace"], note["workspace"]);
    assert_eq!(other["history"]["retrieval"], "default");
    assert_eq!(other["history"]["cards"][0]["sessionId"], "session2");

    let context = "sessiongraph/context?query=fruit&workspace=%2Fone%2Fapp&adaptive=true";
    let active = api.get(context).await;
    let ids = active["note_ids"].as_array().unwrap();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&json!("shared-id")) && ids.contains(&json!("extra")));
    let disabled = api.configure(json!({"context_minimum_cosine":null})).await;
    assert!(disabled["context_minimum_cosine"].is_null());
    assert_eq!(api.get(context).await["context"], "");
    assert_eq!(api.get(search).await["total"], 2);
    api.shutdown().await;
}

#[tokio::test]
async fn disabling_embeddings_stops_http_traffic_and_preserves_cached_notes_across_restart() {
    let home = fixture();
    let rx = model(home.path());
    let api = Sidecar::start(home.path(), &[]).await;
    let note = |id: &str, body: &str| {
        json!({
            "id":id, "scope":"global", "type":"project", "content":body,
        })
    };
    api.request(Method::POST, VAULT, note("cached", "apple trees"), 200)
        .await;
    let before = api.wait_status(|s| s["vault"]["embedded"] == 1).await;
    let inputs = rx.try_recv().unwrap();
    assert_eq!(inputs.len(), 1);
    assert!(inputs[0].contains("apple trees"));

    // The master switch must also silence an otherwise enabled periodic worker.
    let disabled = api
        .configure(json!({"enabled":false,"background":true}))
        .await;
    assert_eq!(disabled["configured"], true);
    assert_eq!(disabled["enabled"], false);
    assert_eq!(disabled["ready"], false);
    for key in ["provider", "model", "endpoint"] {
        assert_eq!(disabled[key], before[key]);
    }
    api.request(Method::POST, VAULT, note("offline", "pear trees"), 200)
        .await;
    api.backfill("all", 400).await;
    let search = "sessiongraph/vault-search?query=pear";
    let result = api.get(search).await;
    assert_eq!(result["retrieval"]["degraded_reason"], "disabled");
    assert_eq!(result["retrieval"]["mode"], "lexical_fallback");
    assert_eq!(result["total"], 1);
    assert_eq!(result["notes"][0]["id"], "offline");
    // The publish path normally queues inference after returning the response.
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(250)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    ));
    api.shutdown().await;

    let api = Sidecar::start(home.path(), &[]).await;
    assert_eq!(api.get(STATUS).await["enabled"], false);
    let status = cli(home.path(), &["embed-status", "--json"]);
    assert_eq!(status["configured"], true);
    assert_eq!(status["ready"], false);
    assert_eq!(status["config"]["enabled"], false);
    let local = cli(home.path(), &["search", "fruit"]);
    assert_eq!(local["retrieval_meta"]["degraded_reason"], "disabled");
    let resumed = api
        .configure(json!({"enabled":true,"background":false}))
        .await;
    assert_eq!(resumed["ready"], true);
    assert_eq!(resumed["vault"]["embedded"], 1);
    assert_eq!(resumed["vault"]["pending"], 1);
    let result = api.get("sessiongraph/vault-search?query=fruit").await;
    assert_eq!(result["retrieval"]["mode"], "hybrid");
    assert_eq!(result["total"], 1);
    assert_eq!(result["notes"][0]["id"], "cached");
    assert_eq!(rx.try_iter().flatten().collect::<Vec<_>>(), ["fruit"]);
    api.shutdown().await;
}

#[tokio::test]
async fn custom_vault_needs_explicit_history_association_even_when_home_has_an_index() {
    let home = fixture();
    let index = home.path().join("sessiongraph.db");
    rusqlite::Connection::open(&index).unwrap().execute_batch(
        "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
         VALUES ('codex-1', 'chatgpt', '/one/app', 1, 2, 'log', 2, 10);
         INSERT INTO entry(session_id, seq, time, kind, text)
         VALUES ('codex-1', 1, 2, 'user', 'Remember that tests run offline')",
    ).unwrap();
    let custom = home.path().join("independent");
    let vault = custom.to_str().unwrap();
    let search = "sessiongraph/vault-search?query=orchard&workspace=%2Fone%2Fapp&history=true";
    let detached = Sidecar::start(home.path(), &["--memory-dir", vault]).await;
    let state = detached
        .configure(json!({"provider":"hash","all_history_workspaces":true}))
        .await;
    assert_eq!(state["history"]["total"], 0);
    let unavailable = detached.get(search).await;
    assert_eq!(unavailable["history"]["degraded"], true, "{unavailable}");
    assert_eq!(unavailable["history"]["cards"], json!([]));
    detached.backfill("history", 400).await;
    assert_eq!(detached.get(VAULT).await["total"], 0);
    detached.shutdown().await;

    // Explicitly linking the same index restores both recall and draft capture.
    let linked = Sidecar::start(
        home.path(),
        &[
            "--memory-dir",
            vault,
            "--sessiongraph-db",
            index.to_str().unwrap(),
        ],
    )
    .await;
    assert_eq!(linked.get(STATUS).await["history"]["total"], 2);
    assert_eq!(
        linked.get(search).await["history"]["cards"][0]["sessionId"],
        "session1"
    );
    let deadline = Instant::now() + WAIT;
    loop {
        let list = linked.get(VAULT).await;
        if list["total"] == 1 {
            assert_eq!(list["notes"][0]["draft"], true);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected an associated draft: {list}"
        );
        sleep(Duration::from_millis(25)).await;
    }
    linked.shutdown().await;
}
