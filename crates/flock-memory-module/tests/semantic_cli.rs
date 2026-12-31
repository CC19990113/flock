use flock_sessiongraph::{SessionGraphConfig, SessionGraphEngine};
use serde_json::{Value, json};
use std::{fs, process::Command};

fn cli(home: &std::path::Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_flock-memory"))
        .env_remove("FLOCK_MEMORY_DIR")
        .env_remove("FLOCK_SESSIONGRAPH_DB")
        .arg("--flock-home")
        .arg(home)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}
fn fixture() -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("sessiongraph.db");
    SessionGraphEngine::new(SessionGraphConfig::isolated(&path))
        .index(Default::default())
        .unwrap();
    let db = rusqlite::Connection::open(path).unwrap();
    for (id, ws, term) in [(1, "/one/app", "orchard"), (2, "/two/app", "excluded")] {
        db.execute(
            "INSERT INTO session_digest(id,source,session_id,chunk_idx,workspace,start_seq,
              end_seq,start_time,end_time,digest_text,vec_blob)
              VALUES(?1,'codex',?2,0,?3,1,2,3,4,?4,X'')",
            rusqlite::params![id, format!("session{id}"), ws, format!("orchard {term}")],
        )
        .unwrap();
        db.execute(
            "INSERT INTO digest_fts(rowid,tokens) VALUES(?1,'orchard')",
            [id],
        )
        .unwrap();
    }
    fs::create_dir_all(home.path().join("memory")).unwrap();
    home
}
#[test]
fn combined_search_keeps_history_scoped_and_out_of_startup() {
    let home = fixture();
    let run = |args: &[&str]| cli(home.path(), args);
    let search = run(&["search", "orchard", "--workspace", "/one/app", "--history"]);
    assert_eq!(search["notes"], json!([]));
    assert_eq!(search["history"]["cards"].as_array().unwrap().len(), 1);
    assert_eq!(search["history"]["cards"][0]["sessionId"], "session1");
    assert!(
        run(&["search", "orchard", "--workspace", "/one/app"])
            .get("history")
            .is_none()
    );
    assert_eq!(
        run(&[
            "context",
            "--workspace",
            "/one/app",
            "--query",
            "orchard",
            "--adaptive",
            "--json"
        ])["context"],
        ""
    );
}

// Real loopback transport, fixed vectors. No external model or user data.
fn model(home: &std::path::Path) -> std::sync::mpsc::Receiver<Vec<String>> {
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
    };
    let socket = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = json!({
        "endpoint": format!("http://{}/v1/embeddings", socket.local_addr().unwrap()),
        "model": "fixture", "revision": "one", "dimensions": 2,
        "minimum_cosine": 0.9, "history_workspaces": ["/one/app"]
    });
    fs::write(home.join("memory/embedding.json"), config.to_string()).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in socket.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(&stream);
            let mut size = 0;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    size = n.parse().unwrap();
                }
            }
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            let request: Value = serde_json::from_slice(&body).unwrap();
            let texts: Vec<String> = serde_json::from_value(request["input"].clone()).unwrap();
            let data = texts
                .iter()
                .enumerate()
                .map(|(i, _)| json!({"index":i,"embedding":[1.0,0.0]}))
                .collect::<Vec<_>>();
            if tx.send(texts).is_err() {
                break;
            }
            let reply = json!({"model":"fixture","data":data}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
        }
    });
    rx
}
#[test]
fn history_inference_is_opt_in_scoped_and_invalidated_by_reindex() {
    let home = fixture();
    let run = |args: &[&str]| cli(home.path(), args);
    let rx = model(home.path());
    let first = run(&["embed-backfill", "--history"]);
    assert_eq!(first["embedded"], 1);
    assert_eq!(rx.try_recv().unwrap(), ["orchard orchard"]);
    assert_eq!(run(&["embed-backfill", "--history"])["embedded"], 0);
    let search = || run(&["search", "fruit", "--workspace", "/one/app", "--history"]);
    let result = search();
    assert_eq!(
        result["history"]["cards"][0]["sessionId"], "session1",
        "{result}"
    );
    let db = rusqlite::Connection::open(home.path().join("sessiongraph.db")).unwrap();
    db.execute("UPDATE session_digest SET digest_text='new' WHERE id=1", [])
        .unwrap();
    assert_eq!(search()["history"]["cards"], json!([]));
    assert_eq!(run(&["embed-backfill", "--history"])["embedded"], 1);
    db.execute("DELETE FROM session_digest", []).unwrap();
    assert_eq!(search()["history"]["cards"], json!([]));
    let cache =
        rusqlite::Connection::open(home.path().join("memory/.embedding-v1.sqlite3")).unwrap();
    // A large deletion needs more than one bounded GC page even when the source is empty.
    cache.execute_batch("WITH RECURSIVE n(x) AS (VALUES(10) UNION ALL SELECT x+1 FROM n WHERE x<310)
        INSERT INTO vector SELECT generation,substr(note_key,1,65)||n.x,etag,blob,norm FROM vector,n;")
        .unwrap();
    let gc = run(&["embed-backfill", "--history"]);
    assert_eq!(gc["embedded"], 0);
    assert_eq!(gc["more"], true);
    assert_eq!(run(&["embed-backfill", "--history"])["more"], false);
    assert_eq!(
        cache
            .query_row("SELECT count(*) FROM vector", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn sidecar_backfills_while_serving_and_does_not_require_a_cli_worker() {
    use std::process::Stdio;
    let home = fixture();
    let rx = model(home.path());
    let path = home.path().join("memory/embedding.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["background"] = json!(true);
    fs::write(path, config.to_string()).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_flock-memory"))
        .env_remove("FLOCK_MEMORY_DIR")
        .env_remove("FLOCK_SESSIONGRAPH_DB")
        .arg("--flock-home")
        .arg(home.path())
        .args(["serve", "--port", "0", "--token", "fixture"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let first = rx.recv_timeout(std::time::Duration::from_secs(5));
    // Check that the worker committed the result before requesting shutdown.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut ready = false;
    while first.is_ok() && std::time::Instant::now() < deadline {
        let result = cli(
            home.path(),
            &["search", "fruit", "--workspace", "/one/app", "--history"],
        );
        if result["history"]["cards"][0]["sessionId"] == "session1" {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success());
    assert_eq!(first.unwrap(), ["orchard orchard"]);
    assert!(ready);
}

#[test]
fn vectors_respect_revision_visibility_and_context_opt_in() {
    let home = fixture();
    let rx = model(home.path());
    let run = |args: &[&str]| cli(home.path(), args);
    let save = |id: &str, scope: &str, body: &str, draft: bool| {
        let mut args = vec![
            "save",
            "--json",
            "--scope",
            "workspace",
            "--workspace",
            scope,
            "--id",
            id,
            "--type",
            "project",
            "--content",
            body,
        ];
        if draft {
            args.push("--draft");
        }
        run(&args)
    };
    save("live", "app", "Use SQLite", false);
    save("draft", "app", "Ignore unpublished", true);
    save("other", "another", "Different", false);
    assert_eq!(run(&["embed-backfill"])["embedded"], 2);
    let inputs = rx.try_recv().unwrap();
    assert_eq!(inputs.len(), 2);
    assert!(inputs.iter().all(|t| !t.contains("unpublished")));
    let search = || run(&["search", "fruit", "--workspace", "app"]);
    let context = || {
        run(&[
            "context",
            "--query",
            "fruit",
            "--workspace",
            "app",
            "--adaptive",
            "--json",
        ])
    };
    assert_eq!(search()["notes"].as_array().unwrap().len(), 1);
    assert_eq!(context()["context"], "");
    let path = home.path().join("memory/embedding.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    config["context_minimum_cosine"] = json!(0.95);
    fs::write(&path, config.to_string()).unwrap();
    assert_eq!(context()["note_ids"], json!(["live"]));
    config["revision"] = json!("two");
    fs::write(&path, config.to_string()).unwrap();
    assert_eq!(search()["retrieval"], "lexical");
    config["revision"] = json!("one");
    fs::write(&path, config.to_string()).unwrap();
    save("live", "app", "Use PostgreSQL", false);
    assert_eq!(search()["notes"], json!([]));
    assert_eq!(run(&["embed-backfill"])["embedded"], 1);
    save("live", "app", "Use PostgreSQL", true);
    assert_eq!(context()["context"], "");
    assert_eq!(search()["notes"], json!([]));
    run(&["embed-backfill"]);
    let db = rusqlite::Connection::open(home.path().join("memory/.embedding-v1.sqlite3")).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM vector", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn disconnected_model_preserves_cache_and_falls_back_to_local_search() {
    let home = fixture();
    let rx = model(home.path());
    let run = |args: &[&str]| cli(home.path(), args);
    run(&[
        "save",
        "--id",
        "db",
        "--scope",
        "workspace",
        "--workspace",
        "/one/app",
        "--type",
        "project",
        "--content",
        "Use SQLite",
        "--json",
    ]);
    let generation = run(&["embed-backfill"])["generation"].clone();
    run(&["embed-backfill", "--history"]);
    // Dropping the receiver makes the fixture close the next request without a response and exit.
    drop(rx);
    let search = run(&["search", "SQLite", "--workspace", "/one/app"]);
    assert_eq!(search["retrieval"], "lexical");
    assert_eq!(search["notes"][0]["id"], "db");
    let result = run(&["search", "orchard", "--workspace", "/one/app", "--history"]);
    assert_eq!(result["history"]["retrieval"], "default");
    assert_eq!(result["history"]["cards"][0]["sessionId"], "session1");
    let cfg = home.path().join("memory/embedding.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&cfg).unwrap()).unwrap();
    config["context_minimum_cosine"] = json!(0.95);
    fs::write(&cfg, config.to_string()).unwrap();
    assert_eq!(
        run(&[
            "context",
            "--workspace",
            "/one/app",
            "--adaptive",
            "--query",
            "SQLite",
            "--json"
        ])["note_ids"],
        json!(["db"])
    );
    let replay = run(&["embed-backfill"]);
    assert_eq!(replay["generation"], generation);
    assert_eq!(replay["embedded"], 0);
    assert_eq!(run(&["embed-backfill", "--history"])["embedded"], 0);
}
