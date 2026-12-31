use super::*;
use serde_json::{Value, json};

fn receipts() -> Value {
    serde_json::from_str(include_str!("receipts.json")).unwrap()
}

#[test]
fn external_runs_need_a_maintainer_until_the_new_attempt_passes() {
    let evidence = receipts();
    for i in 0..2 {
        let run = &evidence["runs"][i];
        let again = &evidence["runs"][i + 2];
        let number = run["pr"].as_u64().unwrap() as u32;
        let head = run["head_sha"].as_str().unwrap();
        let actions = |rows: Vec<&Value>| json!({"total_count":rows.len(),"workflow_runs":rows});
        let first = checks(None, &actions(vec![run]), head, number).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].state, "approval");
        assert_eq!(first[0].attempt, Some(1));
        let next = checks(None, &actions(vec![again, run]), head, number).unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].attempt, Some(2));
        assert_eq!(next[0].state, "passed");
        assert_eq!(next[0].run, first[0].run);
    }
}

const REPO: &str = "CC19990113/flock";
struct Replay(Vec<ReadResult<Value>>);
impl Reader for Replay {
    async fn read(&mut self, repo: &str, _: Query<'_>) -> ReadResult<Value> {
        assert_eq!(repo, REPO);
        self.0.remove(0)
    }
}

// Only commit and run identifiers are historical. Review and branch states
// in these read fixtures are injected to exercise intermediate conditions.
fn detail(row: &Value) -> Value {
    json!({"data":{"viewer":{"login":"reviewer"},"repository":{
        "nameWithOwner":REPO,"databaseId":7,"viewerPermission":"READ",
        "pullRequest":{"number":row["pr"],"state":"OPEN","isDraft":false,
        "baseRef":{"target":{"oid":row["base"]}},"headRefOid":row["head"],"baseRefOid":row["base"],"headRefName":"patch","baseRefName":"master",
        "headRepository":{"nameWithOwner":"contributor/flock"},
        "mergeable":"MERGEABLE","mergeStateStatus":"CLEAN","changedFiles":2,"reviewDecision":null,
        "commits":{"nodes":[{"commit":{"oid":row["head"],"statusCheckRollup":null}}]}}}}})
}
fn empty() -> Value {
    json!({"total_count":0,"workflow_runs":[]})
}

#[tokio::test]
async fn rechecks_the_target_after_collecting_checks() {
    let rows = receipts();
    for pair in rows["merges"].as_array().unwrap()[..9].windows(2) {
        let after = detail(&pair[1]);
        let mut before = after.clone();
        before["data"]["repository"]["pullRequest"]["baseRefOid"] = pair[0]["base"].clone();
        before["data"]["repository"]["pullRequest"]["baseRef"]["target"]["oid"] =
            pair[0]["base"].clone();
        let number = pair[1]["pr"].as_u64().unwrap() as u32;
        let mut read = Replay(vec![Ok(before), Ok(empty()), Ok(after.clone())]);
        assert_eq!(
            observe(&mut read, REPO, 7, number, None).await.unwrap_err(),
            "changed"
        );
        let mut read = Replay(vec![Ok(after.clone()), Ok(empty()), Ok(after)]);
        let fact = observe(&mut read, REPO, 7, number, None).await.unwrap();
        assert_eq!(fact.base, pair[0]["merge"]);
        assert!(fact.blockers.contains(&"no_checks".to_owned()));
    }
}

#[tokio::test]
async fn reconciles_a_created_commit_without_replaying_a_write() {
    let rows = receipts();
    let created = &rows["created"];
    let mut value = detail(&rows["merges"][11]);
    let expectation = Expectation::Branch {
        source: "contributor/flock".into(),
        branch: "patch".into(),
        commit: created["sha"].as_str().unwrap().into(),
        tree: created["tree"].as_str().unwrap().into(),
        parents: serde_json::from_value(created["parents"].clone()).unwrap(),
    };
    let commit = json!({"sha":created["sha"],"commit":{"tree":{"sha":created["tree"]}},
        "parents":[{"sha":created["parents"][0]},{"sha":created["parents"][1]}]});
    for (tip, deleted, outcome) in [
        (&created["parents"][0], false, "created"),
        (&created["sha"], false, "updated"),
        (&rows["merges"][11]["head"], false, "manual"),
        (&created["sha"], true, "manual"), // branch has been deleted
    ] {
        let p = &mut value["data"]["repository"]["pullRequest"];
        p["headRefOid"] = tip.clone();
        p["headRef"] = if deleted {
            Value::Null
        } else {
            json!({"target":{"oid":tip}})
        };
        p["commits"]["nodes"][0]["commit"]["oid"] = tip.clone();
        let mut client = Replay(vec![
            Ok(value.clone()),
            Ok(empty()),
            Ok(commit.clone()),
            Ok(value.clone()),
        ]);
        let fact = observe(&mut client, REPO, 7, 45, Some(&expectation))
            .await
            .unwrap();
        assert_eq!(fact.outcome.as_deref(), Some(outcome));
    }
}

#[test]
fn rejects_paths_and_options_before_spawning_gh() {
    for repo in [
        "org/..",
        "org/a/b",
        "-R/repo",
        "o/r?per_page=1",
        "o/r#x",
        "../r",
        "ssh:org/r",
        "org/%2F",
    ] {
        assert!(gh::valid_repo(repo).is_err());
    }
    assert!(gh::valid_repo(REPO).is_ok());
}
#[tokio::test]
#[ignore = "explicit opt-in, read-only github.com request"]
async fn live_flock_read() {
    let mut client = gh::Gh;
    let result = client.read(REPO, Query::List).await.unwrap();
    let repo = repository(&result, REPO).unwrap();
    let id = repo["databaseId"].as_i64().unwrap();
    let fact = observe(&mut client, REPO, id, 45, None).await.unwrap();
    assert_eq!(fact.state, "MERGED");
    assert!(
        fact.checks
            .iter()
            .any(|check| check.name == "check-attribution")
    );
    assert_eq!(fact.head, receipts()["merges"][11]["head"]);
    eprintln!(
        "Verified PR 45, checks {}, outcome {:?}",
        fact.checks.len(),
        fact.outcome
    );
}

#[tokio::test]
async fn restart_never_replays_merges_or_duplicates_reminders() {
    let home = tempfile::tempdir().unwrap();
    let row = receipts()["merges"][11].clone();
    let expected = Expectation::Merge {
        head: row["head"].as_str().unwrap().into(),
        base: row["base"].as_str().unwrap().into(),
        target: "master".into(),
    };
    let mut value = detail(&row);
    let p = &mut value["data"]["repository"]["pullRequest"];
    p["state"] = json!("MERGED");
    p["mergeCommit"] = json!({"oid":row["merge"],"parents":{"totalCount":2,"nodes":[{"oid":row["head"]},{"oid":row["base"]}]}});
    let store = FlockStore::open(home.path()).unwrap();
    store.github_map_if_current("/one", REPO, 7, None).unwrap();
    store.github_map_if_current("/two", REPO, 7, None).unwrap();
    let roots = std::collections::HashSet::from(["/one".to_owned(), "/two".to_owned()]);
    let mut wrong = Replay(vec![Ok(value.clone()), Ok(empty()), Ok(value.clone())]);
    refresh(&store, &mut wrong, "/one", REPO, 7, 45, Some(&expected))
        .await
        .unwrap();
    assert_eq!(reminders(&store, &roots).unwrap().len(), 1);
    // A subsequent read was interrupted before recording a result.
    store.github_begin("/two", 7, 45).unwrap();
    drop(store);
    let store = FlockStore::open(home.path()).unwrap();
    value["data"]["repository"]["pullRequest"]["mergeCommit"]["parents"]["nodes"] =
        json!([{"oid":row["base"]},{"oid":row["head"]}]);
    for _ in 0..2 {
        let mut remote = Replay(vec![Ok(value.clone()), Ok(empty()), Ok(value.clone())]);
        recover(&store, &mut remote, &roots).await.unwrap();
        assert!(remote.0.is_empty());
        assert!(reminders(&store, &roots).unwrap().is_empty());
        let rows = store.github_rows(None).unwrap();
        assert_eq!(rows[0].revision, 2);
        assert_eq!(
            serde_json::from_str::<Value>(rows[0].snapshot.as_ref().unwrap()).unwrap()["outcome"],
            "merged"
        );
    }
}

#[tokio::test]
async fn project_read_rejects_unmapped_numbers_and_revoked_or_partial_results() {
    let store = FlockStore::open_in_memory().unwrap();
    let load = |number: Option<u32>| {
        serde_json::from_value(json!({"root":"/site","repo":REPO,"number":number})).unwrap()
    };
    let mut remote = Replay(vec![]);
    assert!(
        service::read(&store, &mut remote, load(Some(44)))
            .await
            .is_err()
    );
    let list = json!({"data":{"repository":{"databaseId":7,"nameWithOwner":REPO,"pullRequests":{
        "pageInfo":{"hasNextPage":true},"nodes":[{"number":44,"headRefName":"patch","isDraft":false}]}}}});
    let mut remote = Replay(vec![Ok(list)]);
    let page = service::read(&store, &mut remote, load(None))
        .await
        .unwrap();
    assert_eq!(page["open"][0]["number"], 44);
    assert_eq!(page["partial"], true);
    let data = receipts();
    let d = detail(&data["merges"][9]);
    let action = |i: usize| json!({"total_count":1,"workflow_runs":[data["runs"][i]]});
    let mut remote = Replay(vec![Ok(d.clone()), Ok(action(2)), Ok(d.clone())]);
    let page = service::read(&store, &mut remote, load(Some(44)))
        .await
        .unwrap();
    assert_eq!(page["rows"][0]["snapshot"]["checks"][0]["attempt"], 2);
    let mut remote = Replay(vec![Ok(d.clone()), Ok(action(0)), Ok(d.clone())]);
    let page = service::read(&store, &mut remote, load(Some(44)))
        .await
        .unwrap();
    assert_eq!(page["rows"][0]["fault"], "changed");
    assert_eq!(page["rows"][0]["snapshot"]["checks"][0]["attempt"], 2);
    let mut remote = Replay(vec![
        Ok(d.clone()),
        Ok(json!({"total_count":1,"workflow_runs":[]})),
    ]);
    let page = service::read(&store, &mut remote, load(Some(44)))
        .await
        .unwrap();
    assert_eq!(page["rows"][0]["fault"], "partial");
    let mut remote = Replay(vec![Err("denied")]);
    service::read(&store, &mut remote, load(None))
        .await
        .unwrap();
    assert_eq!(
        store.github_rows(Some("/site")).unwrap()[0]
            .fault
            .as_deref(),
        Some("denied")
    );
}

async fn track(store: &FlockStore, numbers: &[u32]) {
    let mut value = detail(&receipts()["merges"][11]);
    for &number in numbers {
        value["data"]["repository"]["pullRequest"]["number"] = json!(number);
        let mut replay = Replay(vec![Ok(value.clone()), Ok(empty()), Ok(value.clone())]);
        assert_eq!(
            refresh(store, &mut replay, "/one", REPO, 7, number, None)
                .await
                .unwrap(),
            None
        );
    }
}

#[tokio::test]
async fn halted_recovery_invalidates_only_unverified_snapshots() {
    for reason in ["offline", "denied", "limited"] {
        let home = tempfile::tempdir().unwrap();
        let store = FlockStore::open(home.path()).unwrap();
        let roots = std::collections::HashSet::from(["/one".to_owned(), "/two".to_owned()]);
        for root in &roots {
            store.github_map_if_current(root, REPO, 7, None).unwrap();
        }
        track(&store, &[44, 45, 46]).await;
        // A read interrupted before restart must go first, regardless of timestamps.
        store.github_begin("/two", 7, 46).unwrap();
        drop(store);
        let store = FlockStore::open(home.path()).unwrap();
        let mut remote = Replay(vec![Err(reason)]);
        recover(&store, &mut remote, &roots).await.unwrap();
        assert!(remote.0.is_empty());
        let rows = store.github_rows(Some("/two")).unwrap();
        assert_eq!(rows.len(), 3);
        for row in rows {
            assert!(row.snapshot.is_some() && row.checked_at > 0 && !row.pending);
            assert_eq!(
                row.fault.as_deref(),
                Some(if row.number == 46 {
                    reason
                } else {
                    "unverified"
                })
            );
            assert_eq!(row.revision, 2);
        }
        assert_eq!(reminders(&store, &roots).unwrap().len(), 3);
    }
}

fn register_project(store: &FlockStore, name: &str) {
    let root = format!("/{name}");
    store
        .upsert_worktree(
            &serde_json::from_value(json!({
                "id":name,"name":name,"repo_root":root,"path":format!("/trees/{name}"),
                "branch":"feature","base_ref":"master","cow_backend":"fallback_copy",
                "created_at":1,"last_used_at":1
            }))
            .unwrap(),
        )
        .unwrap();
    store.github_map_if_current(&root, REPO, 7, None).unwrap();
}

#[tokio::test]
async fn delayed_worktree_recovers_the_saved_pr_and_clears_the_reminder() {
    let home = tempfile::tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    register_project(&store, "one");
    track(&store, &[45]).await;
    store.github_begin("/one", 7, 45).unwrap();
    drop(store);

    let state = crate::state::HubState::new(FlockStore::open(home.path()).unwrap());
    let roots = std::collections::HashSet::from(["/one".to_owned()]);
    let pending = state.store.github_rows(Some("/one")).unwrap();
    assert!(pending[0].pending && pending[0].snapshot.is_some());
    assert_eq!(
        reminders(&state.store, &roots).unwrap()[0]["reason"],
        "pending"
    );

    // The module is unavailable at boot. No UI request drives recovery.
    let (started, starts) = tokio::sync::watch::channel(());
    let ready = std::cell::Cell::new(false);
    let mut next = detail(&receipts()["merges"][11]);
    next["data"]["repository"]["pullRequest"]["changedFiles"] = json!(8);
    let mut client = Replay(vec![Ok(next.clone()), Ok(empty()), Ok(next)]);
    {
        let recovery =
            service::start_with(state.clone(), starts, async |_| ready.get(), &mut client);
        tokio::pin!(recovery);
        // A notification alone is insufficient if the process is already gone.
        for _ in 0..2 {
            tokio::select! {
                biased;
                _ = &mut recovery => panic!("recovery exited before worktree readiness"),
                _ = std::future::ready(()) => {}
            }
            assert!(state.store.github_rows(Some("/one")).unwrap()[0].pending);
            started.send(()).unwrap();
        }
        ready.set(true);
        tokio::time::timeout(std::time::Duration::from_secs(1), recovery)
            .await
            .unwrap();
    }
    assert!(client.0.is_empty());
    let rows = state.store.github_rows(Some("/one")).unwrap();
    assert!(!rows[0].pending && rows[0].fault.is_none());
    assert_eq!(rows[0].revision, pending[0].revision + 1);
    let saved: Snapshot = serde_json::from_str(rows[0].snapshot.as_deref().unwrap()).unwrap();
    assert_eq!(saved.files, 8);
    assert!(reminders(&state.store, &roots).unwrap().is_empty());
    assert!(
        started.is_closed(),
        "later starts must not repeat boot recovery"
    );
}

#[tokio::test]
async fn worktree_start_during_a_failed_probe_is_not_lost() {
    let state = crate::state::HubState::new(FlockStore::open_in_memory().unwrap());
    register_project(&state.store, "one");
    track(&state.store, &[45]).await;
    let (started, starts) = tokio::sync::watch::channel(());
    let published = std::cell::Cell::new(false);
    let mut client = Denied;
    let recovery = service::start_with(
        state.clone(),
        starts,
        async |_| {
            if published.replace(true) {
                return true;
            }
            // The replacement is published before the first, stale probe returns.
            started.send(()).unwrap();
            false
        },
        &mut client,
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), recovery)
        .await
        .unwrap();
    let rows = state.store.github_rows(Some("/one")).unwrap();
    assert_eq!(rows[0].fault.as_deref(), Some("denied"));
    assert!(rows[0].snapshot.is_some() && !rows[0].pending);
}

#[tokio::test]
async fn disabled_worktree_waiter_releases_the_hub_on_shutdown() {
    let state = crate::state::HubState::new(FlockStore::open_in_memory().unwrap());
    let weak = std::sync::Arc::downgrade(&state);
    let recovery = start(state.clone());
    tokio::pin!(recovery);
    tokio::select! {
        biased;
        _ = &mut recovery => panic!("no module has started"),
        _ = std::future::ready(()) => {}
    }
    drop(state);
    assert!(weak.upgrade().is_none());
    tokio::time::timeout(std::time::Duration::from_secs(1), recovery)
        .await
        .unwrap();
}

#[derive(Default)]
struct Denied;
impl Reader for Denied {
    async fn read(&mut self, repo: &str, query: Query<'_>) -> ReadResult<Value> {
        assert_eq!(repo, REPO);
        assert!(matches!(query, Query::Detail(45)));
        Err("denied")
    }
}

#[tokio::test]
async fn admin_routes_share_the_local_board_and_enforce_registered_roots() {
    use crate::state::{HubState, sessiongraph_tests::serve};
    use reqwest::StatusCode;

    let home = tempfile::tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    register_project(&store, "site");
    let state = HubState::new(store);
    let addr = serve(crate::build_router(state.clone())).await;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let api = format!("http://{addr}/api/v1/github");
    let project = format!("{api}/project?root=%2Fsite");
    let items = format!("{api}/reminders");
    // Exercise the real auth and body layers without contacting GitHub.
    let invalid = || {
        http.post(format!("{api}/read")).json(&json!({
            "root":"/site","repo":REPO,"number":0
        }))
    };
    for request in [http.get(&project), http.get(&items), invalid()] {
        let response = request
            .header("x-flock-peer", "reader")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for request in [http.get(&project), http.get(&items), invalid()] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    // The real test Hub has no sidecar. Exercise the downstream route group
    // with an isolated administrator and a local reader in place of gh.
    let ready = service::routes::<Denied>()
        .route_layer(axum::middleware::from_fn(
            crate::auth::require_admin_middleware,
        ))
        .layer(axum::Extension(crate::auth::AuthRole::Admin))
        .with_state(state);
    let addr = serve(ready).await;
    let api = format!("http://{addr}/api/v1/github");
    let project = format!("{api}/project?root=%2Fsite");
    let items = format!("{api}/reminders");
    let read = |number| {
        http.post(format!("{api}/read")).json(&json!({
            "root":"/site","repo":REPO,"number":number
        }))
    };
    assert_eq!(
        read(0).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.get(format!("{api}/project?root=%2Fother"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{api}/read"))
            .json(&json!({"root":"/other","repo":REPO,"number":45}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{api}/read"))
            .json(&json!({"root":"/site","repo":"x".repeat(8192)}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let local = |url: String| {
        let request = http.get(url);
        async move {
            let reply = request.send().await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            reply.json::<Value>().await.unwrap()
        }
    };
    assert_eq!(local(project.clone()).await, json!({"repo":REPO,"rows":[]}));
    let window = FlockStore::open(home.path()).unwrap();
    assert_eq!(read(45).send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        window.github_rows(Some("/site")).unwrap()[0]
            .fault
            .as_deref(),
        Some("denied")
    );
    assert_eq!(local(project.clone()).await["rows"][0]["fault"], "denied");
    assert_eq!(local(items.clone()).await["items"][0]["reason"], "denied");
    let value = detail(&receipts()["merges"][11]);
    let mut remote = Replay(vec![Ok(value.clone()), Ok(empty()), Ok(value)]);
    recover(&window, &mut remote, &["/site".into()].into())
        .await
        .unwrap();
    assert_eq!(local(project).await["rows"][0]["revision"], 2);
    assert_eq!(local(items).await["items"], json!([]));
}

#[tokio::test]
async fn late_list_failure_cannot_invalidate_a_newer_window_read() {
    struct OtherWindow(FlockStore);
    impl Reader for OtherWindow {
        async fn read(&mut self, _: &str, query: Query<'_>) -> ReadResult<Value> {
            assert!(matches!(query, Query::List));
            let fresh = self.0.github_begin("/two", 7, 45).unwrap();
            // Simulate the wall clock moving backwards. Ordering must come
            // from SQLite, even when the refreshed snapshot is identical.
            assert!(
                self.0
                    .github_finish(&fresh, Ok(fresh.previous.as_deref().unwrap()), 1)
                    .unwrap()
            );
            Err("limited")
        }
    }

    let home = tempfile::tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    for root in ["/one", "/two"] {
        store.github_map_if_current(root, REPO, 7, None).unwrap();
    }
    track(&store, &[44, 45]).await;
    let mut window = OtherWindow(FlockStore::open(home.path()).unwrap());
    let query = serde_json::from_value(json!({"root":"/one","repo":REPO})).unwrap();
    let page = service::read(&store, &mut window, query).await.unwrap();
    assert_eq!(page["error"], "limited");
    let rows = window.0.github_rows(Some("/two")).unwrap();
    let row = |n| rows.iter().find(|r| r.number == n).unwrap();
    assert_eq!(row(44).fault.as_deref(), Some("limited"));
    assert_eq!(row(45).fault, None);
    assert_eq!(row(45).revision, 1);
}

#[tokio::test]
async fn superseded_startup_read_still_respects_rate_limit_and_keeps_foreground_results() {
    struct Window(FlockStore);
    impl Reader for Window {
        async fn read(&mut self, _: &str, query: Query<'_>) -> ReadResult<Value> {
            assert!(matches!(query, Query::Detail(46)));
            assert!(
                self.0
                    .github_rows(Some("/two"))
                    .unwrap()
                    .iter()
                    .all(|r| r.pending)
            );
            // Complete both the in-flight PR and one still waiting in the queue.
            for number in [46, 44] {
                let ticket = self.0.github_begin("/two", 7, number).unwrap();
                assert!(
                    self.0
                        .github_finish(&ticket, Ok(ticket.previous.as_deref().unwrap()), 20)
                        .unwrap()
                );
            }
            Err("limited")
        }
    }

    let home = tempfile::tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    for root in ["/one", "/two"] {
        store.github_map_if_current(root, REPO, 7, None).unwrap();
    }
    track(&store, &[44, 45, 46]).await;
    store.github_begin("/one", 7, 46).unwrap();
    let roots = ["/one".into(), "/two".into()].into();
    let mut other = Window(FlockStore::open(home.path()).unwrap());
    recover(&store, &mut other, &roots).await.unwrap();
    let items = reminders(&store, &roots).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["number"], 45);
    assert_eq!(items[0]["reason"], "unverified");
    for row in store.github_rows(Some("/one")).unwrap() {
        assert!(!row.pending);
        if row.number != 45 {
            assert_eq!(row.checked_at, 20);
            assert_eq!(row.revision, 1);
        }
    }
}

#[tokio::test]
async fn ignores_runs_explicitly_linked_only_to_another_pr_on_the_same_commit() {
    let data = receipts();
    let mut d = detail(&data["merges"][9]);
    let mut other = data["runs"][0].clone();
    other["pull_requests"] = json!([{"number": 45}]);
    let mut own = data["runs"][2].clone();
    own["id"] = json!(123);
    own["pull_requests"] = json!([{"number": 43}, {"number": 44}]);
    let commit = &mut d["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"];
    commit["statusCheckRollup"] = json!({"contexts":{"totalCount":2,"nodes":[
        {"__typename":"CheckRun","id":"other","name":"other PR job","status":"COMPLETED",
         "conclusion":"FAILURE","checkSuite":{"workflowRun":{"databaseId":other["id"]}}},
        {"__typename":"StatusContext","id":"shared","context":"shared status","state":"SUCCESS"}
    ]}});
    let runs = json!({"total_count":2,"workflow_runs":[other,own]});
    let mut client = Replay(vec![Ok(d.clone()), Ok(runs), Ok(d)]);
    let fact = observe(&mut client, REPO, 7, 44, None).await.unwrap();
    assert!(fact.blockers.is_empty(), "{:?}", fact.blockers);
    assert_eq!(fact.checks.len(), 2);
    assert!(fact.checks.iter().any(|check| check.id == "shared"));
    assert!(fact.checks.iter().any(|check| check.run == Some(123)));
}

#[cfg(unix)]
#[tokio::test]
async fn manager_worktree_start_wakes_recovery_and_clears_a_pending_read() {
    use flock_core::ModuleId;

    let home = tempfile::tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    register_project(&store, "one");
    store.github_begin("/one", 7, 45).unwrap();
    drop(store);
    let state = crate::state::HubState::new(FlockStore::open(home.path()).unwrap());
    let roots = std::collections::HashSet::from(["/one".to_owned()]);
    let pr = detail(&receipts()["merges"][11]);
    let mut client = Replay(vec![Ok(pr.clone()), Ok(empty()), Ok(pr)]);
    {
        let recovery = service::start_with_reader(state.clone(), &mut client);
        tokio::pin!(recovery);
        tokio::select! {
            biased;
            _ = &mut recovery => panic!("recovery returned before the module started"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(
            reminders(&state.store, &roots).unwrap()[0]["reason"],
            "pending"
        );
        state.modules.start_mock_worktree(&state, home.path()).await;
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), recovery).await;
        state
            .modules
            .stop_module(&state, ModuleId::Worktree)
            .await
            .unwrap();
        result.expect("manager notification should wake the waiting recovery");
    }
    assert!(client.0.is_empty());
    assert!(reminders(&state.store, &roots).unwrap().is_empty());
    let rows = state.store.github_rows(Some("/one")).unwrap();
    assert!(!rows[0].pending && rows[0].fault.is_none() && rows[0].snapshot.is_some());
}

#[tokio::test]
async fn expired_approval_reminders_request_verification_instead_of_showing_a_decision() {
    let store = FlockStore::open_in_memory().unwrap();
    register_project(&store, "one");
    let data = receipts();
    let pr = detail(&data["merges"][9]);
    let runs = json!({"total_count":1,"workflow_runs":[data["runs"][0]]});
    let mut remote = Replay(vec![Ok(pr.clone()), Ok(runs), Ok(pr)]);
    let snapshot = observe(&mut remote, REPO, 7, 44, None).await.unwrap();
    let saved = serde_json::to_string(&snapshot).unwrap();
    let roots = std::collections::HashSet::from(["/one".to_owned()]);
    let pr = detail(&data["merges"][11]);
    let mut remote = Replay(vec![Ok(pr.clone()), Ok(empty()), Ok(pr)]);
    let clean = observe(&mut remote, REPO, 7, 45, None).await.unwrap();
    let ticket = store.github_begin("/one", 7, 45).unwrap();
    store
        .github_finish(&ticket, Ok(&serde_json::to_string(&clean).unwrap()), 1)
        .unwrap();
    assert!(reminders(&store, &roots).unwrap().is_empty());

    for (time, reason) in [(1, "stale"), (flock_core::now_unix_ms() as i64, "approval")] {
        let ticket = store.github_begin("/one", 7, 44).unwrap();
        store.github_finish(&ticket, Ok(&saved), time).unwrap();
        assert_eq!(reminders(&store, &roots).unwrap()[0]["reason"], reason);
    }
}
