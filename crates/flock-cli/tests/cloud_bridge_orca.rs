//! Exercise the flock binary, including recovery across separate --once runs.
#![cfg(unix)]

use anyhow::Result;
use axum::{
    extract::Request,
    http::StatusCode,
    middleware::{Next, from_fn},
};
use flock_core::{
    CreateFederationTokenRequest, DeliveryStatus, SendMessageResponse,
    UpdateFederationConfigRequest,
};
use flock_hub::{HubState, queue::validate_and_enqueue};
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{net::TcpListener, process::Command, sync::Notify, time::timeout};

const SESSION: &str = "3540ecf3-47c3-4876-b825-81bf5d6b3595";
const REQUEST: &str = "0d6f3f0e-6b0d-4b8e-9d4c-3f2a1b0c9d8e";

fn mock_orca(program: &Path) -> Result<()> {
    // Match Orca's agent command specs, including wait's nonzero timeout exit.
    let script = r#"#!/bin/sh
[ -z "${FLOCK_CLOUD_TOKEN+x}${FLOCK_ADMIN_TOKEN+x}${FLOCK_AUTH_TOKEN+x}${GPTBOTS_API_KEY+x}${XAI_API_KEY+x}" ] || exit 4
[ "$1" = agent ] || exit 5
if [ "$#" = 9 ]; then
  [ "$2" = send ] && [ "$7" = --retry-request ] && [ "$8" = REQUEST ] && [ "$9" = --json ] || exit 5
  echo replay >> "$0.calls"
else
  [ "$#" = 7 ] && [ "$7" = --json ] || exit 5
  echo "$2" >> "$0.calls"
fi
case "$2" in
send)
  [ "$3" = --id ] && [ "$4" = orca_session_id:SESSION ] && [ "$5" = --text ] || exit 5
  if [ "$#" = 7 ]; then
    printf '%s' "$6" > "$0.prompt"
    echo '{"ok":false,"error":{"code":"runtime_timeout","message":"private diagnostic","data":{"orchestrationRequestId":"REQUEST"}}}'
    exit 1
  fi
  printf '%s' "$6" | cmp - "$0.prompt" || exit 5
  echo '{"ok":true,"result":{"status":"accepted","receipt":{"kind":"chat","orcaSessionId":"SESSION","requestId":"REQUEST","delivery":"admitted_submitted"}}}' ;;
wait)
  [ "$3" = --request-id ] && [ "$4" = REQUEST ] && [ "$5" = --timeout ] && [ "$6" = 140 ] || exit 5
  if [ ! -f "$0.waited" ]; then
    : > "$0.waited"
    echo '{"ok":true,"result":{"orcaSessionId":"SESSION","requestId":"REQUEST","status":"timed_out","stage":"turn_running"}}'
    exit 2
  fi
  echo '{"ok":true,"result":{"orcaSessionId":"SESSION","requestId":"REQUEST","status":"done","turn":"own","outcome":"success"}}' ;;
read)
  [ "$3" = --id ] && [ "$4" = orca_session_id:SESSION ] && [ "$5" = --limit ] && [ "$6" = 100 ] || exit 5
  cat "$0.read" ;;
*) exit 5 ;;
esac
"#.replace("SESSION", SESSION).replace("REQUEST", REQUEST);
    fs::write(program, script)?;
    fs::set_permissions(program, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

async fn queue_message(home: &Path) -> Result<(Arc<HubState>, String, SendMessageResponse)> {
    let store = FlockStore::open(&home.join("hub"))?;
    let hub = HubState::with_tokens(store, Some("local".into()), Some("admin".into()));
    hub.federation
        .update_config(UpdateFederationConfigRequest {
            enabled: Some(true),
            ..Default::default()
        })
        .await?;
    hub.store.upsert_peer(&serde_json::from_value(json!({
        "id":"orca-test","display_name":"Orca","harness_kind":"cloud",
        "endpoint":{"kind":"cloud_pull","node_id":"orca-test"}
    }))?)?;
    let token = hub
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "test".into(),
            remote_node_id: Some("orca-test".into()),
            preset: Some("cloud-peer".into()),
            scopes: Some(vec!["cloud:inbox".into(), "cloud:reply".into()]),
        })
        .await?
        .token;
    hub.store.ensure_room(Some("room"), None)?;
    hub.store
        .set_room_cloud_opt_in_peers("room", &["orca-test".into()])?;
    let sent = validate_and_enqueue(
        &hub,
        serde_json::from_value(json!({
            "room_id":"room","from_peer":"human","content":"你好 --json",
            "attachments":[{"name":"note","text":"line 2  \n"}],
            "targets":[{"peer_id":"orca-test","session_strategy":{"kind":"auto"}}]
        }))?,
    )
    .await?;
    Ok((hub, token, sent))
}

#[derive(Default)]
struct AckGate {
    attempts: AtomicUsize,
    received: Notify,
    release: Notify,
}

// Block the first ACK response to test contention, then lose it after the Hub commits.
async fn serve(hub: Arc<HubState>, gate: Arc<AckGate>) -> Result<String> {
    let app = flock_hub::build_router(hub).layer(from_fn(move |req: Request, next: Next| {
        let gate = gate.clone();
        async move {
            let ack = req.uri().path().ends_with("/inbox/ack");
            let mut response = next.run(req).await;
            if ack && gate.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                gate.received.notify_one();
                gate.release.notified().await;
                *response.status_mut() = StatusCode::BAD_GATEWAY;
            }
            response
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok(url)
}

#[tokio::test]
async fn orca_once_recovers_the_send_receipt_wait_and_ack() -> Result<()> {
    let home = tempfile::tempdir()?;
    let (hub, token, sent) = queue_message(home.path()).await?;
    let gate = Arc::new(AckGate::default());
    let url = serve(hub.clone(), gate.clone()).await?;
    let id = &sent.deliveries[0].id;
    let delivery = || hub.store.get_delivery(id).unwrap().unwrap();

    // /tmp can be mounted noexec. Keep the executable beside the test binary.
    let bin = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let program = bin.path().join("mock orca");
    mock_orca(&program)?;
    let run = || async {
        let output = timeout(
            Duration::from_secs(10),
            Command::new(env!("CARGO_BIN_EXE_flock"))
                .env_clear()
                .env("HOME", home.path())
                .env("FLOCK_HOME", home.path())
                .env("PATH", "/usr/bin:/bin")
                .env("FLOCK_CLOUD_TOKEN", &token)
                .env("GPTBOTS_API_KEY", "dummy")
                .env("XAI_API_KEY", "dummy")
                .args([
                    "cloud-bridge",
                    "orca",
                    "--once",
                    "--peer",
                    "orca-test",
                    "--room",
                    "room",
                    "--session",
                    &format!("orca_session_id:{SESSION}"),
                    "--url",
                    &url,
                    "--executable",
                ])
                .arg(&program)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .expect("--once hung")
        .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(!stderr.contains(&token) && !stderr.contains("你好") && output.stdout.is_empty());
        (output.status.success(), stderr)
    };
    let (ok, err) = run().await;
    assert!(
        !ok && err.contains("receipt") && !err.contains("private diagnostic"),
        "{err}"
    );
    assert_eq!(delivery().status, DeliveryStatus::Dispatched);
    assert_eq!(hub.store.list_room_messages("room", 10)?.len(), 1);
    let file = fs::read_dir(home.path().join("cloud-bridge"))?
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap();
    let state = || -> Value {
        let raw = fs::read_to_string(&file).unwrap();
        assert!(
            !raw.contains(&token)
                && !raw.contains("你好")
                && !raw.contains("Orca reply")
                && !raw.contains("private diagnostic")
        );
        serde_json::from_str(&raw).unwrap()
    };
    assert_eq!(state()["orca_requests"][id]["retry_request"], REQUEST);
    assert!(hub.store.set_delivery_lease_until(id, Some(0))?);
    let (ok, err) = run().await;
    assert!(!ok && err.contains("waiting"), "{err}");
    assert_eq!(state()["orca_requests"][id], REQUEST);
    assert_eq!(delivery().status, DeliveryStatus::Dispatched);
    let prompt = fs::read_to_string(program.with_extension("prompt"))?;
    assert!(prompt.starts_with("[Flock ") && prompt.ends_with("]\n你好 --json\n\nline 2  \n"));
    // Orca trims chat history text. Older entries may be omitted from a complete latest turn.
    fs::write(
        program.with_extension("read"),
        json!({"ok":true,"result":{
            "kind":"chat","source":"chat","state":"done","orcaSessionId":SESSION,"limited":true,
            "entries":[{"kind":"message","role":"user","text":prompt.trim()},
                       {"kind":"message","role":"assistant","text":"Orca reply"}]
        }})
        .to_string(),
    )?;
    assert!(hub.store.set_delivery_lease_until(id, Some(0))?);
    let resumed = run();
    tokio::pin!(resumed);
    tokio::select! {
        result = &mut resumed => panic!("exited before ACK: {result:?}"),
        _ = gate.received.notified() => {}
    }
    assert_eq!(delivery().status, DeliveryStatus::Delivered);
    assert_eq!(state()["pending_ack"], *id);
    let (ok, err) = run().await;
    assert!(!ok && err.contains("another bridge"), "{err}");
    gate.release.notify_one();
    let (ok, err) = resumed.await;
    assert!(!ok && err.contains("502"), "{err}");
    let (ok, err) = run().await;
    assert!(ok, "{err}");
    assert_eq!(gate.attempts.load(Ordering::SeqCst), 2);
    let saved = state();
    assert!(saved["pending_ack"].is_null() && saved["orca_requests"].is_null());
    assert_eq!(
        fs::read_to_string(program.with_extension("calls")).unwrap(),
        "send\nreplay\nwait\nwait\nread\n"
    );
    let messages = hub.store.list_room_messages("room", 10)?;
    assert_eq!(messages.len(), 2);
    let reply = messages
        .iter()
        .find(|m| m.from_peer == "orca-test")
        .unwrap();
    assert_eq!(reply.reply_to.as_ref(), Some(&sent.message_id));
    assert_eq!(reply.content, "Orca reply");
    Ok(())
}
