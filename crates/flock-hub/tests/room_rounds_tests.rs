use flock_core::{
    FlockError, RoomRoundDenial, RoomRoundStatus, can_publish_summary,
    can_publish_summary_with_epoch, canonicalize_participants,
};
use flock_hub::{HubState, build_router};
use flock_store::{FlockStore, RoomRoundWriteError};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, sync::Barrier, thread};
use uuid::Uuid;

const AB: [(&str, &str); 2] = [("local", "alpha"), ("local", "beta")];
const BA: [(&str, &str); 2] = [AB[1], AB[0]];

fn store_with_rooms() -> FlockStore {
    let store = FlockStore::open_in_memory().unwrap();
    for room in ["one", "two"] {
        store.ensure_room(Some(room), None).unwrap();
    }
    store
}

#[test]
fn canonical_pairs_are_sorted_trimmed_deduplicated_and_unambiguous() {
    let canonical = canonicalize_participants(&AB).unwrap();
    assert_eq!(canonical, r#"[["local","alpha"],["local","beta"]]"#);
    assert_eq!(canonicalize_participants(&BA).unwrap(), canonical);
    assert_eq!(
        canonicalize_participants(&[BA[0], (" local", " alpha "), AB[0]]).unwrap(),
        canonical
    );
    let pairs = [("z", "a"), ("a", "z"), ("a", "a"), ("a", "a,\"b")];
    assert_eq!(
        canonicalize_participants(&pairs).unwrap(),
        r#"[["a","a"],["a","a,\"b"],["a","z"],["z","a"]]"#
    );
    for invalid in [&AB[..0], &[(" ", "beta")][..], &[("local", "\t")][..]] {
        assert!(matches!(
            canonicalize_participants(invalid),
            Err(FlockError::InvalidRequest(_))
        ));
    }
}

// Separate connections exercise SQLite contention, not the mutex shared by store clones.
fn race<T: Send>(home: &Path, run: impl Fn(FlockStore, usize) -> T + Sync) -> Vec<T> {
    let stores: Vec<_> = (0..6)
        .map(|_| FlockStore::attach_adapter(home).unwrap())
        .collect();
    let barrier = Barrier::new(stores.len());
    thread::scope(|scope| {
        let handles: Vec<_> = stores
            .into_iter()
            .enumerate()
            .map(|(i, store)| {
                let (barrier, run) = (&barrier, &run);
                scope.spawn(move || {
                    barrier.wait();
                    run(store, i)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    })
}

#[test]
fn simultaneous_opposite_claims_converge_and_only_one_close_wins() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("one"), None).unwrap();
    let claims = race(dir.path(), |db, i| {
        let pairs = if i % 2 == 0 { AB } else { BA };
        let claim = db
            .claim_room_round("one", "root", "topic", &pairs, pairs[0].1)
            .unwrap();
        if claim.created {
            assert_eq!(claim.round.coordinator_peer, pairs[0].1);
        }
        claim
    });
    assert_eq!(claims.iter().filter(|claim| claim.created).count(), 1);
    let winner = &claims[0].round;
    assert!(claims.iter().all(|claim| claim.round == *winner));
    assert_eq!(
        store.list_room_rounds("one").unwrap(),
        std::slice::from_ref(winner)
    );

    let closes = race(dir.path(), |db, _| {
        db.close_round(
            "one",
            &winner.round_id,
            "human",
            Some(winner.authority_epoch),
        )
    });
    assert_eq!(closes.iter().filter(|result| result.is_ok()).count(), 1);
    for err in closes.into_iter().filter_map(Result::err) {
        assert!(matches!(
            err,
            RoomRoundWriteError::Denied(RoomRoundDenial::Closed)
        ));
    }
    let retry = store
        .claim_room_round("one", "root", "topic", &BA, "beta")
        .unwrap();
    assert!(!retry.created);
    assert_eq!(retry.round.round_id, winner.round_id);
    assert_eq!(retry.round.coordinator_peer, winner.coordinator_peer);
    assert_eq!(retry.round.status, RoomRoundStatus::Closed);
    assert_eq!(retry.round.authority_epoch, winner.authority_epoch + 1);
}

#[test]
fn claim_trims_root_and_topic_and_collapses_duplicate_participants() {
    let store = store_with_rooms();
    let duplicates = [("a", "1"), ("a", "1"), ("b", "2")];
    let first = store
        .claim_room_round("one", " root\t", " design ", &duplicates, " 1 ")
        .unwrap();
    assert!(first.created);
    assert_eq!(first.round.root_id, "root");
    assert_eq!(first.round.topic, "design");
    assert_eq!(first.round.coordinator_peer, "1");
    let reverse = [("b", "2"), ("a", "1")];
    for (root, topic) in [
        ("root", "design"),
        (" root ", "design"),
        ("root", " design "),
    ] {
        let retry = store
            .claim_room_round("one", root, topic, &reverse, "2")
            .unwrap();
        assert!(!retry.created);
        assert_eq!(retry.round, first.round);
    }
    for (root, topic) in [(" ", "design"), ("root", "\t")] {
        assert!(matches!(
            store.claim_room_round("one", root, topic, &reverse, "2"),
            Err(FlockError::InvalidRequest(_))
        ));
    }
}

#[test]
fn room_root_topic_and_node_qualified_participant_sets_do_not_merge() {
    let store = store_with_rooms();
    let mut ids = std::collections::HashSet::new();
    for (room, root, topic, pairs) in [
        ("one", "root", "topic", AB),
        ("two", "root", "topic", AB),
        ("one", "other", "topic", AB),
        ("one", "root", "other", AB),
        ("one", "root", "topic", [AB[0], ("remote", "beta")]),
        ("one", "root", "topic", [AB[0], ("local", "gamma")]),
    ] {
        let claim = store
            .claim_room_round(room, root, topic, &pairs, "alpha")
            .unwrap();
        assert!(claim.created);
        assert!(ids.insert(claim.round.round_id));
    }
    assert_eq!(store.list_room_rounds("one").unwrap().len(), 5);
    assert_eq!(store.list_room_rounds("two").unwrap().len(), 1);
    assert!(matches!(
        store.claim_room_round("absent", "root", "topic", &AB, "alpha"),
        Err(FlockError::NotFound(_))
    ));
}

#[test]
fn authority_requires_open_coordinator_or_human_and_the_observed_epoch() {
    let store = store_with_rooms();
    let round = store
        .claim_room_round("one", "root", "topic", &AB, "alpha")
        .unwrap()
        .round;
    let id = &round.round_id;
    let epoch = round.authority_epoch;
    let check =
        |caller, expected| store.check_summary_publish_permission("one", id, caller, expected);
    assert!(!can_publish_summary(&round, "beta"));
    assert!(!can_publish_summary_with_epoch(&round, "beta", epoch));
    assert!(matches!(
        check("beta", epoch - 1),
        Err(RoomRoundWriteError::Denied(RoomRoundDenial::ProposalOnly))
    ));
    assert!(matches!(
        check("beta", epoch),
        Err(RoomRoundWriteError::Denied(RoomRoundDenial::ProposalOnly))
    ));
    assert!(matches!(
        store.close_round("one", id, "beta", None),
        Err(RoomRoundWriteError::Denied(RoomRoundDenial::ProposalOnly))
    ));
    assert!(matches!(
        store.close_round("one", id, "human", Some(epoch - 1)),
        Err(RoomRoundWriteError::Denied(
            RoomRoundDenial::StaleEpoch { .. }
        ))
    ));
    for caller in ["alpha", "human"] {
        assert!(can_publish_summary(&round, caller));
        assert!(can_publish_summary_with_epoch(&round, caller, epoch));
        assert_eq!(check(caller, epoch).unwrap(), round);
        for stale in [epoch - 1, epoch + 1] {
            assert!(!can_publish_summary_with_epoch(&round, caller, stale));
            assert!(matches!(
                check(caller, stale),
                Err(RoomRoundWriteError::Denied(
                    RoomRoundDenial::StaleEpoch { .. }
                ))
            ));
        }
    }
    let closed = store.close_round("one", id, "alpha", Some(epoch)).unwrap();
    assert_eq!(closed.status, RoomRoundStatus::Closed);
    assert_eq!(closed.authority_epoch, epoch + 1);
    assert!(matches!(
        check("beta", epoch),
        Err(RoomRoundWriteError::Denied(RoomRoundDenial::ProposalOnly))
    ));
    for caller in ["alpha", "human"] {
        assert!(!can_publish_summary(&closed, caller));
        for observed in [epoch, closed.authority_epoch] {
            assert!(!can_publish_summary_with_epoch(&closed, caller, observed));
            assert!(matches!(
                check(caller, observed),
                Err(RoomRoundWriteError::Denied(RoomRoundDenial::Closed))
            ));
        }
    }
}

#[test]
fn closing_at_sqlite_epoch_limit_fails_without_mutating_the_round() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("one"), None).unwrap();
    let round = store
        .claim_room_round("one", "root", "topic", &AB, "alpha")
        .unwrap()
        .round;
    let id = &round.round_id;
    let db = rusqlite::Connection::open(dir.path().join("flock.db")).unwrap();
    let set_epoch = |epoch: i64| {
        db.execute(
            "UPDATE room_rounds SET authority_epoch = ?1 WHERE round_id = ?2",
            rusqlite::params![epoch, id],
        )
    };
    assert!(set_epoch(-1).is_err());
    assert_eq!(set_epoch(i64::MAX).unwrap(), 1);
    let before = store.get_room_round("one", id).unwrap().unwrap();
    assert_eq!(before.authority_epoch, i64::MAX as u64);
    assert!(matches!(
        store.close_round("one", id, "alpha", Some(before.authority_epoch)),
        Err(RoomRoundWriteError::Denied(RoomRoundDenial::EpochExhausted))
    ));
    assert_eq!(store.get_room_round("one", id).unwrap().unwrap(), before);
    assert_eq!(set_epoch(i64::MAX - 1).unwrap(), 1);
    let closed = store.close_round("one", id, "human", None).unwrap();
    assert_eq!(closed.authority_epoch, i64::MAX as u64);
    assert_eq!(closed.status, RoomRoundStatus::Closed);
}

#[test]
fn existing_database_gains_rounds_on_open_and_deletion_cascades() {
    let dir = tempfile::tempdir().unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    store.ensure_room(Some("one"), None).unwrap();
    drop(store);
    // Simulate a pre-rounds database without duplicating the rest of the schema.
    rusqlite::Connection::open(dir.path().join("flock.db"))
        .unwrap()
        .execute_batch("DROP TABLE room_rounds")
        .unwrap();
    let store = FlockStore::open(dir.path()).unwrap();
    let round = store
        .claim_room_round("one", "root", "topic", &AB, "alpha")
        .unwrap()
        .round;
    drop(store);
    let store = FlockStore::open(dir.path()).unwrap();
    let id = &round.round_id;
    assert_eq!(
        store.get_room_round("one", id).unwrap().as_ref(),
        Some(&round)
    );
    assert!(store.delete_room("one").unwrap());
    store.ensure_room(Some("one"), None).unwrap();
    assert!(store.list_room_rounds("one").unwrap().is_empty());
}

struct Api {
    node_id: String,
    client: Client,
    base: String,
    admin: String,
    peer: String,
    server: tokio::task::JoinHandle<()>,
}

impl Api {
    async fn start() -> Self {
        let peer = Uuid::new_v4().to_string();
        let admin = Uuid::new_v4().to_string();
        let state =
            HubState::with_tokens(store_with_rooms(), Some(peer.clone()), Some(admin.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/api/v1/rooms", listener.local_addr().unwrap());
        let node_id = state.federation.config_snapshot().await.node_id;
        let app = build_router(state).into_make_service_with_connect_info::<SocketAddr>();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            node_id,
            client: Client::new(),
            base,
            admin,
            peer,
            server,
        }
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.admin)
    }

    fn post(&self, path: &str, peer: Option<&str>, body: &Value) -> RequestBuilder {
        let req = self.client.post(format!("{}{path}", self.base)).json(body);
        match peer {
            Some(id) => req.bearer_auth(&self.peer).header("x-flock-peer", id),
            None => req.bearer_auth(&self.admin),
        }
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn response(req: RequestBuilder, status: StatusCode) -> Value {
    let res = req.send().await.unwrap();
    let actual = res.status();
    let body = res.text().await.unwrap();
    assert_eq!(actual, status, "{body}");
    serde_json::from_str(&body).unwrap()
}

fn claim_body() -> Value {
    json!({"root_id":"root", "topic":"topic", "participants":[["local","chatgpt"],["local","dsh"]]})
}

#[tokio::test]
async fn http_claim_read_authorize_close_and_reject_late_writers() {
    let api = Api::start().await;
    let claim = "/one/rounds/claim";
    let mut body = claim_body();
    let first = response(api.post(claim, Some("codex"), &body), StatusCode::OK).await;
    assert_eq!(first["created"], true);
    let round = &first["round"];
    assert_eq!(round["status"], "open");
    assert_eq!(round["coordinator_peer"], "chatgpt");
    body["participants"].as_array_mut().unwrap().reverse();
    let second = response(api.post(claim, Some("dsh"), &body), StatusCode::OK).await;
    assert_eq!(second, json!({"created":false, "round":round}));
    let id = round["round_id"].as_str().unwrap();
    let path = format!("/one/rounds/{id}");
    assert_eq!(response(api.get(&path), StatusCode::OK).await, *round);
    assert_eq!(
        response(api.get("/one/rounds"), StatusCode::OK).await,
        json!([round])
    );
    let guard = format!("{path}/summary-authorization");
    let close = format!("{path}/close");
    let epoch = round["authority_epoch"].as_u64().unwrap();
    let current = json!({"expected_authority_epoch":epoch});
    let stale = json!({"expected_authority_epoch":epoch - 1});
    for endpoint in [&guard, &close] {
        let denied = response(
            api.post(endpoint, Some("dsh"), &current),
            StatusCode::FORBIDDEN,
        )
        .await;
        assert!(denied["error"].as_str().unwrap().contains("proposal-only"));
        let conflict = response(api.post(endpoint, None, &stale), StatusCode::CONFLICT).await;
        assert!(
            conflict["error"]
                .as_str()
                .unwrap()
                .contains("stale authority_epoch")
        );
    }
    for caller in [Some("chatgpt"), None] {
        let allowed = response(api.post(&guard, caller, &current), StatusCode::OK).await;
        assert_eq!(allowed, json!({"allowed":true, "authority_epoch":epoch}));
    }
    let closed = response(api.post(&close, None, &json!({})), StatusCode::OK).await;
    assert_eq!(closed["status"], "closed");
    assert_eq!(closed["authority_epoch"], epoch + 1);
    for observed in [epoch, epoch + 1] {
        let late = json!({"expected_authority_epoch": observed});
        let err = response(
            api.post(&guard, Some("chatgpt"), &late),
            StatusCode::CONFLICT,
        )
        .await;
        assert!(err["error"].as_str().unwrap().contains("closed"));
    }
}

#[tokio::test]
async fn http_claim_resolves_local_aliases_but_not_remote_namesakes() {
    let api = Api::start().await;
    let claim = "/one/rounds/claim";
    let mut body = claim_body();
    body["participants"] = json!([["remote", "chatgpt"], ["local", "dsh"]]);
    response(
        api.post(claim, Some("chatgpt"), &body),
        StatusCode::FORBIDDEN,
    )
    .await;

    body["coordinator_peer"] = json!(" @CODEX ");
    body["participants"] = json!([
        ["remote", "codex"],
        [" local ", " @codex "],
        ["local", "dsh"]
    ]);
    let first = response(api.post(claim, Some("chatgpt"), &body), StatusCode::OK).await;
    assert_eq!(first["created"], true);
    assert_eq!(first["round"]["coordinator_peer"], "chatgpt");
    assert_eq!(
        first["round"]["canonical_participants_json"],
        canonicalize_participants(&[
            (api.node_id.as_str(), "chatgpt"),
            (api.node_id.as_str(), "dsh"),
            ("remote", "codex")
        ])
        .unwrap()
    );
    body["coordinator_peer"] = json!("dsh");
    body["participants"] = json!([
        ["local", "dsh"],
        ["local", "chatgpt"],
        ["remote", "codex"],
        ["local", "codex"]
    ]);
    let again = response(api.post(claim, Some("dsh"), &body), StatusCode::OK).await;
    assert_eq!(again["created"], false);
    assert_eq!(again["round"], first["round"]);
    body["participants"][2][1] = json!("chatgpt");
    let other = response(api.post(claim, Some("dsh"), &body), StatusCode::OK).await;
    assert_eq!(other["created"], true);
    assert_ne!(other["round"]["round_id"], first["round"]["round_id"]);
}

#[tokio::test]
async fn http_mutations_require_unambiguous_identity_and_the_correct_room() {
    let api = Api::start().await;
    let claim = "/one/rounds/claim";
    let body = claim_body();
    let missing = api
        .client
        .post(format!("{}{claim}", api.base))
        .bearer_auth(&api.peer)
        .json(&body);
    response(missing, StatusCode::FORBIDDEN).await;
    for invalid in ["human", "@human", "unregistered", "chatgpt,dsh"] {
        response(api.post(claim, Some(invalid), &body), StatusCode::FORBIDDEN).await;
    }
    let mut delegated = body.clone();
    delegated["coordinator_peer"] = json!("   ");
    response(api.post(claim, None, &delegated), StatusCode::BAD_REQUEST).await;
    delegated["coordinator_peer"] = json!(" codex ");
    response(
        api.post(claim, Some("dsh"), &delegated),
        StatusCode::FORBIDDEN,
    )
    .await;
    let created = response(api.post(claim, None, &delegated), StatusCode::OK).await;
    assert_eq!(created["created"], true);
    assert_eq!(created["round"]["coordinator_peer"], "chatgpt");
    let id = created["round"]["round_id"].as_str().unwrap();
    let epoch = json!({"expected_authority_epoch":created["round"]["authority_epoch"]});
    let wrong = format!("/two/rounds/{id}");
    response(api.get(&wrong), StatusCode::NOT_FOUND).await;
    for op in ["close", "summary-authorization"] {
        response(
            api.post(&format!("{wrong}/{op}"), None, &epoch),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    let path = format!("/one/rounds/{id}/summary-authorization");
    response(
        api.post(&path, Some("human"), &epoch),
        StatusCode::FORBIDDEN,
    )
    .await;
    let duplicate = api
        .post(&path, Some("chatgpt"), &epoch)
        .header("x-flock-peer", "dsh");
    response(duplicate, StatusCode::FORBIDDEN).await;
    for invalid in [
        json!({}),
        json!({"caller_peer":"human", "expected_authority_epoch":1}),
    ] {
        let res = api.post(&path, Some("dsh"), &invalid).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
    response(api.post(&path, Some("chatgpt"), &epoch), StatusCode::OK).await;
}
