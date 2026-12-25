use super::*;
use flock_core::{
    CreateFederationTokenRequest, CreateRemoteHubRequest, RedeemFederationInviteClientRequest,
    UpdateFederationConfigRequest, generate_federation_token,
};
use serde_json::json;
use std::{fs, sync::atomic::Ordering};
use tokio::net::TcpListener;

struct Fixture {
    dir: tempfile::TempDir,
    origin: String,
    ca: String,
    access: String,
}

impl Fixture {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let server = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let ca = server.cert.pem();
        let access = "ab".repeat(32);
        let cert = dir.path().join("cert.pem");
        let key = dir.path().join("key.pem");
        let token = dir.path().join("relay.token");
        fs::write(&cert, &ca).unwrap();
        fs::write(&key, server.signing_key.serialize_pem()).unwrap();
        fs::write(&token, &access).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("wss://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            relay::serve(listener, &cert, &key, &token).await.unwrap();
        });
        Self {
            dir,
            origin,
            ca,
            access,
        }
    }

    async fn hub(&self, name: &str) -> Arc<HubState> {
        let path = self.dir.path().join(name);
        fs::create_dir_all(&path).unwrap();
        let state =
            HubState::with_tokens(flock_store::FlockStore::open(&path).unwrap(), None, None);
        let config = &state.federation.config_path;
        fs::write(config.with_file_name("relay-ca.pem"), &self.ca).unwrap();
        fs::write(config.with_file_name("relay.token"), &self.access).unwrap();
        let view = state
            .federation
            .update_config(UpdateFederationConfigRequest {
                enabled: Some(true),
                display_name: Some(name.into()),
                iroh_enabled: Some(false),
                relay_url: Some(self.origin.clone()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!serde_json::to_string(&view).unwrap().contains(&self.access));
        assert!(!fs::read_to_string(config).unwrap().contains(&self.access));
        federation::spawn_hub_connection_supervisor(state.clone());
        state
    }
}

async fn wait_for(condition: impl AsyncFn() -> bool) {
    timeout(Duration::from_secs(8), async {
        while !condition().await {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn relay_only_invite_and_bidirectional_rpc() {
    let test = Fixture::start().await;
    let a = test.hub("alpha").await;
    let b = test.hub("beta").await;
    let invite = a
        .federation
        .create_invite(&a, Default::default())
        .await
        .unwrap();
    assert_eq!(invite.summary.url, test.origin);
    assert!(invite.summary.fallback_urls.is_empty());
    let result = b
        .federation
        .redeem_invite_client(
            &b,
            RedeemFederationInviteClientRequest {
                invite_code: invite.invite_code,
                peer_prefix: None,
            },
        )
        .await
        .unwrap();
    assert!(result.bidirectional);
    assert!(a.federation.list_active_invites().await.is_empty());
    wait_for(async || {
        a.federation.outbound_conns.read().await.len() == 1
            && b.federation.outbound_conns.read().await.len() == 1
    })
    .await;
    for (hub, other) in [(&a, "beta"), (&b, "alpha")] {
        let remote = hub.store.list_remote_hubs().unwrap().pop().unwrap();
        let result = hub
            .federation
            .probe_and_sync_hub(hub, &remote.id)
            .await
            .unwrap();
        assert!(result.ok, "{:?}", result.error);
        assert_eq!(result.transport_kind.as_deref(), Some("wss-relay"));
        assert_eq!(result.node_info.unwrap().display_name, other);
    }
    let clear = UpdateFederationConfigRequest {
        relay_url: Some(String::new()),
        ..Default::default()
    };
    assert!(
        b.federation
            .update_config(clear)
            .await
            .unwrap()
            .relay_url
            .is_none()
    );
    wait_for(async || {
        a.federation.inbound_conns.read().await.is_empty()
            && a.federation.outbound_conns.read().await.is_empty()
            && b.federation.inbound_conns.read().await.is_empty()
            && b.federation.outbound_conns.read().await.is_empty()
    })
    .await;
}

#[tokio::test]
async fn direct_failure_uses_relay_with_bound_scopes_reconnect_and_revocation() {
    let test = Fixture::start().await;
    let a = test.hub("alpha").await;
    let b = test.hub("beta").await;
    let node_id = b.federation.config_snapshot().await.node_id;
    let auth = a
        .federation
        .create_inbound_token(CreateFederationTokenRequest {
            label: "restricted".into(),
            remote_node_id: Some(node_id.clone()),
            scopes: Some(vec![flock_core::INFO.into()]),
            preset: None,
        })
        .await
        .unwrap();
    let summary = b
        .federation
        .create_remote_hub(
            &b,
            CreateRemoteHubRequest {
                display_name: "alpha".into(),
                url: "http://127.0.0.1:0".into(),
                fallback_urls: vec![],
                auth_token: auth.token,
                peer_prefix: None,
                enabled: true,
                auto_sync_peers: true,
                exposed_remote_peers: None,
            },
        )
        .await
        .unwrap();
    let remote = b.store.get_remote_hub(&summary.id).unwrap().unwrap();
    assert!(!crate::workspace_sync::use_http_transport(&b, &remote).await);
    let conn = b.federation.get_active_conn_for_hub(&remote).await.unwrap();
    assert_eq!(conn.transport_kind().await.as_deref(), Some("wss-relay"));
    let info = conn
        .send_rpc("info", json!({}), CONNECT_TIMEOUT)
        .await
        .unwrap();
    assert_eq!(info["display_name"], "alpha");
    assert!(
        conn.send_rpc("get_peers", json!({}), CONNECT_TIMEOUT)
            .await
            .is_err()
    );
    assert_eq!(
        a.federation.inbound_conns.read().await[&node_id]
            .verified_node_id
            .as_ref(),
        Some(&node_id)
    );
    conn.close_notify.notify_one();
    wait_for(async || {
        b.federation
            .get_active_conn_for_hub(&remote)
            .await
            .is_some_and(|c| c.conn_id != conn.conn_id)
    })
    .await;
    let fresh = b.federation.get_active_conn_for_hub(&remote).await.unwrap();
    assert!(
        a.federation
            .revoke_inbound_token(&auth.summary.id)
            .await
            .unwrap()
    );
    wait_for(async || fresh.disconnected.load(Ordering::Acquire)).await;
    assert!(a.federation.inbound_conns.read().await.is_empty());
}

#[tokio::test]
async fn blind_records_are_authenticated_and_large_frames_round_trip() {
    let test = Fixture::start().await;
    let state = test.hub("alpha").await;
    let secret = generate_federation_token();
    let (left, right) = timeout(CONNECT_TIMEOUT, async {
        tokio::join!(
            open(&state.federation, &test.origin, &secret, LISTEN),
            open(&state.federation, &test.origin, &secret, DIAL),
        )
    })
    .await
    .unwrap();
    let (mut left, mut right) = (left.unwrap(), right.unwrap());
    let data = vec![42; 1024 * 1024];
    let (tx, rx) = tokio::join!(
        left.writer.send(&data),
        right.reader.receive(MAX_FED_FRAME_BYTES)
    );
    tx.unwrap();
    assert_eq!(rx.unwrap(), data);

    let plaintext = format!("SYNTHETIC_PRIVATE_RPC {secret}");
    right.writer.send(plaintext.as_bytes()).await.unwrap();
    let record = binary(&mut left.reader.0).await.unwrap();
    for value in [secret.as_bytes(), b"SYNTHETIC_PRIVATE_RPC"] {
        assert!(!record.windows(value.len()).any(|v| v == value));
    }
    let mut tampered = record.clone();
    tampered[0] ^= 1;
    let mut output = vec![0; record.len()];
    let mut session = left.reader.1.lock().unwrap();
    assert!(session.read_message(&tampered, &mut output).is_err());
    let n = session.read_message(&record, &mut output).unwrap();
    assert_eq!(&output[1..n], plaintext.as_bytes());
    assert!(session.read_message(&record, &mut output).is_err());
}

#[tokio::test]
async fn relay_rejects_wrong_access_token_untrusted_cert_and_wrong_psk() {
    let test = Fixture::start().await;
    let hub = test.hub("alpha").await;
    let manager = &hub.federation;
    let route = [7; 32];
    assert!(
        register(manager, "wss://unconfigured.invalid", LISTEN, &route)
            .await
            .is_err()
    );
    let token_file = manager.config_path.with_file_name("relay.token");
    fs::write(&token_file, "ac".repeat(32)).unwrap();
    assert!(
        register(manager, &test.origin, LISTEN, &route)
            .await
            .is_err()
    );
    fs::write(&token_file, &test.access).unwrap();
    let ca_file = manager.config_path.with_file_name("relay-ca.pem");
    fs::remove_file(&ca_file).unwrap();
    assert!(
        register(manager, &test.origin, LISTEN, &route)
            .await
            .is_err()
    );
    fs::write(ca_file, &test.ca).unwrap();
    let mut a = register(manager, &test.origin, LISTEN, &route)
        .await
        .unwrap();
    let mut b = register(manager, &test.origin, DIAL, &route).await.unwrap();
    assert_eq!(binary(&mut a).await.unwrap(), relay::READY);
    assert_eq!(binary(&mut b).await.unwrap(), relay::READY);
    let (first, second) = (generate_federation_token(), generate_federation_token());
    let (a, b) = timeout(CONNECT_TIMEOUT, async {
        tokio::join!(handshake(a, &first, LISTEN), handshake(b, &second, DIAL))
    })
    .await
    .unwrap();
    assert!(a.is_err() && b.is_err());
}

#[tokio::test]
async fn failed_relay_invite_does_not_leave_an_authorized_callback() {
    let test = Fixture::start().await;
    let a = test.hub("alpha").await;
    let b = test.hub("beta").await;
    let invite = a
        .federation
        .create_invite(&a, Default::default())
        .await
        .unwrap();
    fs::write(
        b.federation.config_path.with_file_name("relay.token"),
        "cd".repeat(32),
    )
    .unwrap();
    let request = RedeemFederationInviteClientRequest {
        invite_code: invite.invite_code,
        peer_prefix: None,
    };
    assert!(
        b.federation
            .redeem_invite_client(&b, request.clone())
            .await
            .is_err()
    );
    assert!(
        b.federation
            .config_snapshot()
            .await
            .inbound_tokens
            .is_empty()
    );
    assert_eq!(a.federation.list_active_invites().await.len(), 1);
    b.federation
        .update_config(UpdateFederationConfigRequest {
            enabled: Some(false),
            relay_url: Some(String::new()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        b.federation
            .redeem_invite_client(&b, request)
            .await
            .is_err()
    );
    assert!(!b.federation.is_enabled().await);
    assert!(
        b.federation
            .config_snapshot()
            .await
            .inbound_tokens
            .is_empty()
    );
}

#[tokio::test]
async fn duplicate_registration_cannot_displace_a_pair_and_text_is_rejected() {
    let test = Fixture::start().await;
    let a = test.hub("alpha").await;
    let manager = &a.federation;
    let route = [33; 32];
    let mut left = register(manager, &test.origin, LISTEN, &route)
        .await
        .unwrap();
    let mut right = register(manager, &test.origin, DIAL, &route).await.unwrap();
    assert_eq!(binary(&mut left).await.unwrap(), relay::READY);
    assert_eq!(binary(&mut right).await.unwrap(), relay::READY);
    let mut duplicate = register(manager, &test.origin, DIAL, &route).await.unwrap();
    assert!(
        timeout(Duration::from_secs(2), binary(&mut duplicate))
            .await
            .unwrap()
            .is_err()
    );
    let opaque = vec![9; RECORD_MAX];
    left.send(Message::binary(opaque.clone())).await.unwrap();
    assert_eq!(binary(&mut right).await.unwrap(), opaque);
    left.send(Message::text("SYNTHETIC_FORBIDDEN"))
        .await
        .unwrap();
    assert!(
        timeout(Duration::from_secs(2), right.next())
            .await
            .unwrap()
            .is_none_or(|v| matches!(v, Err(_) | Ok(Message::Close(_))))
    );
}

#[tokio::test]
async fn hello_precedes_already_queued_frames_on_new_links() {
    use flock_core::FederationFrame;
    let test = Fixture::start().await;
    let state = test.hub("alpha").await;
    let secret = generate_federation_token();
    let (local, peer) = timeout(CONNECT_TIMEOUT, async {
        tokio::join!(
            open(&state.federation, &test.origin, &secret, LISTEN),
            open(&state.federation, &test.origin, &secret, DIAL),
        )
    })
    .await
    .unwrap();
    let mut peer = peer.unwrap();
    let (conn, rx) = FederationLinkConn::new(Some(test.origin.clone()), None, None);
    conn.tx.try_send(FederationFrame::Ping { ts: 123 }).unwrap();
    let conn = Arc::new(conn);
    let task = tokio::spawn(federation_transport::drive_federation_link(
        state,
        conn.clone(),
        rx,
        None,
        false,
        FederationFrameTransport::Relay(local.unwrap()),
    ));
    let next_frame = async |reader: &mut Reader| {
        let bytes = timeout(CONNECT_TIMEOUT, reader.receive(MAX_FED_FRAME_BYTES))
            .await
            .unwrap()
            .unwrap();
        serde_json::from_slice::<FederationFrame>(&bytes).unwrap()
    };
    assert!(matches!(
        next_frame(&mut peer.reader).await,
        FederationFrame::Hello { .. }
    ));
    assert!(matches!(
        next_frame(&mut peer.reader).await,
        FederationFrame::Ping { ts: 123 }
    ));
    conn.close_notify.notify_one();
    timeout(CONNECT_TIMEOUT, task).await.unwrap().unwrap();
}
