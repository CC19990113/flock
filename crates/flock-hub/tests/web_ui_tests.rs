use flock_core::FederationListenMode;
use flock_hub::{serve, HubState};
use flock_store::FlockStore;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::net::TcpListener;

async fn spawn_test_hub() -> (String, String, String, Arc<HubState>) {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let peer_token = "peer-token-webui".to_string();
    let admin_token = "admin-token-webui".to_string();
    let state = HubState::with_tokens(store, Some(peer_token.clone()), Some(admin_token.clone()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let state_bg = Arc::clone(&state);
    tokio::spawn(async move {
        let _keep_dir = dir;
        let _ = serve(listener, state_bg).await;
    });

    (base_url, peer_token, admin_token, state)
}

#[tokio::test]
async fn web_ui_session_exchange_is_admin_issued_and_single_use() {
    let (base_url, peer_token, admin_token, _state) = spawn_test_hub().await;
    let http = reqwest::Client::new();

    // Unauthenticated and peer tokens cannot issue web UI session codes.
    let unauth = http
        .post(format!("{base_url}/api/v1/ui/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status().as_u16(), 401);

    let peer = http
        .post(format!("{base_url}/api/v1/ui/session"))
        .bearer_auth(&peer_token)
        .send()
        .await
        .unwrap();
    assert_eq!(peer.status().as_u16(), 403);

    // Admin token issues a 30s one-time code.
    let issued_resp = http
        .post(format!("{base_url}/api/v1/ui/session"))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(issued_resp.status().as_u16(), 200);
    let issued: Value = issued_resp.json().await.unwrap();
    let code = issued["code"].as_str().unwrap().to_string();
    assert!(issued["url"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{base_url}/?code=")));

    // First exchange succeeds on loopback and returns admin token.
    let ex1 = http
        .post(format!("{base_url}/api/v1/ui/exchange"))
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex1.status().as_u16(), 200);
    let ex1_body: Value = ex1.json().await.unwrap();
    assert_eq!(ex1_body["token"].as_str(), Some(admin_token.as_str()));
    assert_eq!(ex1_body["is_admin"].as_bool(), Some(true));

    // Replaying the same code fails with 401.
    let ex2 = http
        .post(format!("{base_url}/api/v1/ui/exchange"))
        .json(&json!({ "code": code }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex2.status().as_u16(), 401);
}

#[tokio::test]
async fn web_ui_routes_are_strictly_loopback_only_even_with_federation_enabled() {
    let (base_url, _peer_token, admin_token, _state) = spawn_test_hub().await;
    let http = reqwest::Client::new();

    // Enable federation with allow_any_tunnel_host to verify Web UI stays loopback-only.
    let cfg_resp = http
        .put(format!("{base_url}/api/v1/federation/config"))
        .bearer_auth(&admin_token)
        .json(&json!({
            "enabled": true,
            "listen_mode": FederationListenMode::LoopbackOnly,
            "allow_any_tunnel_host": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cfg_resp.status().as_u16(), 200);

    // Non-loopback Host must receive 403 on every Web UI route.
    for (method, path) in [
        ("GET", "/"),
        ("GET", "/favicon.png"),
        ("GET", "/assets/test.js"),
        ("POST", "/api/v1/ui/exchange"),
    ] {
        let req = if method == "GET" {
            http.get(format!("{base_url}{path}"))
        } else {
            http.post(format!("{base_url}{path}"))
                .json(&json!({ "code": "abc" }))
        };
        let resp = req
            .header("Host", "remote-node.ts.net")
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status().as_u16(),
            403,
            "expected 403 for non-loopback {method} {path}"
        );
    }

    // Loopback GET / succeeds (200 when embedded, 503 when dist absent) with security headers.
    let index = http.get(format!("{base_url}/")).send().await.unwrap();
    let status = index.status().as_u16();
    assert!(
        status == 200 || status == 503,
        "unexpected loopback GET / status: {status}"
    );
    assert_eq!(
        index
            .headers()
            .get("x-frame-options")
            .and_then(|v| v.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        index
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
}
