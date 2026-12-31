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
        "baseRef":{"target":{"oid":row["base"]}},"headRef":{"target":{"oid":row["head"]}},"headRefOid":row["head"],"baseRefOid":row["base"],"headRefName":"patch","baseRefName":"master",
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
    let result = client
        .read(
            REPO,
            Query::List {
                state: "OPEN",
                after: None,
            },
        )
        .await
        .unwrap();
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
        "totalCount":88,"pageInfo":{"hasNextPage":true,"endCursor":"cursor-1"},
        "nodes":[{"number":44,"title":"Add import","author":{"login":"dev"},"updatedAt":"2026-12-30T12:00:00Z",
        "headRefName":"patch","baseRefName":"master","isDraft":false,
        "mergeable":"CONFLICTING","reviewDecision":"CHANGES_REQUESTED","headRefOid":"new",
        "commits":{"nodes":[{"commit":{"oid":"new","statusCheckRollup":{"state":"FAILURE"}}}]}},
        {"number":45,"headRefName":"older","headRefOid":"new",
        "commits":{"nodes":[{"commit":{"oid":"old","statusCheckRollup":{"state":"SUCCESS"}}}]}}]}}}});
    let mut remote = Replay(vec![Ok(list)]);
    let page = service::read(&store, &mut remote, load(None))
        .await
        .unwrap();
    assert_eq!(page["open"][0]["number"], 44);
    assert_eq!(page["partial"], true);
    assert_eq!(page["open"][0]["title"], "Add import");
    assert_eq!(page["open"][0]["author"], "dev");
    assert_eq!(page["open"][0]["base"], "master");
    assert_eq!(page["open"][0]["ci"], "FAILURE");
    assert_eq!(page["open"][0]["mergeable"], "CONFLICTING");
    assert_eq!(page["open"][0]["review"], "CHANGES_REQUESTED");
    assert!(page["open"][1]["ci"].is_null());
    assert_eq!(page["total"], 88);
    assert_eq!(page["next"], "cursor-1");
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
    register_at(store, name, &format!("/{name}"));
}

fn register_at(store: &FlockStore, name: &str, root: &str) {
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
    store.github_map_if_current(root, REPO, 7, None).unwrap();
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
    for request in [
        http.get(&project),
        http.get(&items),
        invalid(),
        http.post(format!("{api}/queue")).json(&json!({})),
    ] {
        let response = request
            .header("x-flock-peer", "reader")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for request in [
        http.get(&project),
        http.get(&items),
        invalid(),
        http.post(format!("{api}/queue")).json(&json!({})),
    ] {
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
    let enqueue = || {
        http.post(format!("{api}/queue")).json(&json!({
            "root":"/site","repo":REPO,"version":0,"action":{"kind":"add","numbers":[45]}
        }))
    };
    assert_eq!(
        enqueue()
            .header("x-flock-peer", "dsh")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let result = enqueue().send().await.unwrap();
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.json::<Value>().await.unwrap()["queue"]["version"], 1);
    assert_eq!(
        enqueue().send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn late_list_failure_cannot_invalidate_a_newer_window_read() {
    struct OtherWindow(FlockStore);
    impl Reader for OtherWindow {
        async fn read(&mut self, _: &str, query: Query<'_>) -> ReadResult<Value> {
            assert!(matches!(query, Query::List { .. }));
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

#[tokio::test]
async fn browses_merged_pages_only_for_the_mapped_repo() {
    let store = FlockStore::open_in_memory().unwrap();
    let load = |repo: &str| {
        serde_json::from_value(
            json!({"root":"/site","repo":repo,"state":"MERGED","after":"cursor-1"}),
        )
        .unwrap()
    };
    store.github_map_if_current("/site", REPO, 7, None).unwrap();
    let mut remote = Replay(vec![Ok(
        json!({"data":{"repository":{"databaseId":7,"nameWithOwner":REPO,"pullRequests":{
        "totalCount":51,"pageInfo":{"hasNextPage":false},"nodes":[{"number":44,"headRefName":"patch","isDraft":false}]}}}}),
    )]);
    assert!(
        service::read(&store, &mut remote, load("other/site"))
            .await
            .is_err()
    );
    let page = service::read(&store, &mut remote, load(REPO))
        .await
        .unwrap();
    assert_eq!(page["state"], "MERGED");
    assert_eq!(page["items"][0]["number"], 44);
    assert!(page["open"].is_null());
    assert!(page["next"].is_null());
}

#[tokio::test]
async fn file_inspection_rejects_mismatched_versions_and_keeps_patches_out_of_storage() {
    let store = FlockStore::open_in_memory().unwrap();
    store.github_map_if_current("/one", REPO, 7, None).unwrap();
    track(&store, &[45]).await;
    let row = receipts()["merges"][11].clone();
    let selection = |head: &Value| {
        serde_json::from_value(json!({"root":"/one","repo":REPO,"number":45,
        "head":head,"base":row["base"],"revision":1,"view":"files","page":1}))
        .unwrap()
    };
    let check = detail(&row);
    let diff = json!([{"filename":"new.rs","previous_filename":"old.rs","status":"renamed","additions":1,"deletions":1,"patch":"-old\n+new"},
        {"filename":"icon.png","status":"added","additions":0,"deletions":0}]);
    let mut remote = Replay(vec![Ok(check.clone()), Ok(diff.clone()), Ok(check.clone())]);
    let stale = inspect::inspect(&store, &mut remote, selection(&row["base"]))
        .await
        .unwrap();
    assert_eq!(stale["error"], "changed");
    let page = inspect::inspect(&store, &mut remote, selection(&row["head"]))
        .await
        .unwrap();
    assert_eq!(page["files"][0]["patch"], "-old\n+new");
    assert_eq!(page["files"][0]["previous"], "old.rs");
    assert!(page["files"][1]["patch"].is_null());
    assert!(
        !store.github_rows(Some("/one")).unwrap()[0]
            .snapshot
            .as_ref()
            .unwrap()
            .contains("new.rs")
    );
    let mut changed = check.clone();
    changed["data"]["repository"]["pullRequest"]["baseRefOid"] = row["head"].clone();
    let mut remote = Replay(vec![Ok(check), Ok(diff), Ok(changed)]);
    let page = inspect::inspect(&store, &mut remote, selection(&row["head"]))
        .await
        .unwrap();
    assert_eq!(page, json!({"error":"changed"}));
}

#[tokio::test]
async fn inspects_review_decisions_inline_comments_and_discussion() {
    let store = FlockStore::open_in_memory().unwrap();
    store.github_map_if_current("/one", REPO, 7, None).unwrap();
    track(&store, &[45]).await;
    let row = receipts()["merges"][11].clone();
    let mut response = detail(&row);
    let p = &mut response["data"]["repository"]["pullRequest"];
    let comment =
        json!({"author":{"login":"alice"},"body":"Please test this","createdAt":"2026-12-29"});
    p["reviews"] = json!({"totalCount":1,"nodes":[{"author":{"login":"dev"},"body":"Looks good","state":"APPROVED","commit":{"oid": row["base"]}}]});
    p["reviewThreads"] = json!({"totalCount":1,"nodes":[{"path":"a.rs","isResolved":false,"isOutdated":true,"line":8,"comments":{"totalCount":2,"nodes":[comment]}}]});
    p["comments"] = json!({"totalCount":1,"nodes":[comment]});
    let selection = serde_json::from_value(json!({"root":"/one","repo":REPO,"number":45,
        "head":row["head"],"base":row["base"],"revision":1,"view":"reviews","page":1}))
    .unwrap();
    let result = inspect::inspect(&store, &mut Replay(vec![Ok(response)]), selection)
        .await
        .unwrap();
    assert_eq!(result["reviews"][0]["state"], "APPROVED");
    assert_eq!(result["reviews"][0]["commit"], row["base"]);
    assert_eq!(result["threads"][0]["comments"][0]["author"], "alice");
    assert_eq!(result["threads"][0]["outdated"], true);
    assert_eq!(result["comments"][0]["body"], "Please test this");
    assert_eq!(result["partial"], true);
}

#[test]
fn queue_order_respects_dependencies_and_rejects_old_windows() {
    let store = FlockStore::open_in_memory().unwrap();
    register_project(&store, "one");
    let edit = |version, action: Value| {
        queue::edit(
            &store,
            "/one",
            REPO,
            7,
            version,
            serde_json::from_value(action).unwrap(),
        )
    };
    assert!(edit(0, json!({"kind":"add","numbers":[44,45,46]})).is_ok());
    assert!(edit(0, json!({"kind":"remove","number":44})).is_err());
    edit(1, json!({"kind":"depend","number":45,"after":44})).unwrap();
    assert!(edit(2, json!({"kind":"depend","number":44,"after":45})).is_err());
    assert!(edit(2, json!({"kind":"remove","number":44})).is_err());
    assert!(edit(2, json!({"kind":"move","number":45,"up":true})).is_err());
    edit(2, json!({"kind":"move","number":46,"up":true})).unwrap();
    edit(3, json!({"kind":"pause","paused":true})).unwrap();
    let board = service::board(&store, "/one").unwrap();
    assert_eq!(board["queue"]["version"], 4);
    assert_eq!(board["queue"]["items"][1]["number"], 46);
    assert_eq!(board["queue"]["paused"], true);
}

fn ready_pr(row: &Value) -> Value {
    let mut remote = detail(row);
    let repo = &mut remote["data"]["repository"];
    repo["viewerPermission"] = json!("WRITE");
    let p = &mut repo["pullRequest"];
    p["reviewDecision"] = json!("APPROVED");
    p["commits"]["nodes"][0]["commit"]["statusCheckRollup"] = json!({"state":"SUCCESS","contexts":{"totalCount":1,"nodes":[{
        "id":"test","__typename":"CheckRun","name":"unit tests","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true}]}});
    remote
}

fn approved(row: &Value) -> queue::Approval {
    serde_json::from_value(json!({"number":row["pr"],"revision":1,"account":"reviewer","target":"master","head":row["head"],"base":row["base"]})).unwrap()
}

struct MergeStub {
    writes: Vec<(u32, String)>,
    response: ReadResult<String>,
}
impl queue::Writer for MergeStub {
    async fn merge(&mut self, repo: &str, number: u32, head: &str) -> ReadResult<String> {
        assert_eq!(repo, REPO);
        self.writes.push((number, head.to_owned()));
        self.response.clone()
    }
}

#[tokio::test]
async fn uncertain_merge_is_never_replayed_and_recovers_by_both_parents() {
    let home = tempfile::tempdir().unwrap();
    let store = FlockStore::open(home.path()).unwrap();
    register_project(&store, "one");
    let row = receipts()["merges"][9].clone();
    let open = ready_pr(&row);
    let mut remote = Replay(vec![
        Ok(open.clone()),
        Ok(empty()),
        Ok(open.clone()),
        Ok(open.clone()),
        Ok(empty()),
        Ok(open.clone()),
        Err("timeout"),
    ]);
    let mut writer = MergeStub {
        writes: vec![],
        response: Err("timeout"),
    };
    refresh(&store, &mut remote, "/one", REPO, 7, 44, None)
        .await
        .unwrap();
    queue::edit(
        &store,
        "/one",
        REPO,
        7,
        0,
        serde_json::from_value(json!({"kind":"add","numbers":[44,45]})).unwrap(),
    )
    .unwrap();
    let mut decision = approved(&row);
    decision.number = 45;
    assert!(
        queue::approve(
            &store,
            &mut remote,
            &mut writer,
            "/one",
            REPO,
            7,
            1,
            decision
        )
        .await
        .is_err()
    );
    queue::approve(
        &store,
        &mut remote,
        &mut writer,
        "/one",
        REPO,
        7,
        1,
        approved(&row),
    )
    .await
    .unwrap();
    drop(store);
    let store = FlockStore::open(home.path()).unwrap();
    let queue = service::board(&store, "/one").unwrap()["queue"].clone();
    assert_eq!(queue["pending"]["approval"]["number"], 44);
    assert!(
        queue::approve(
            &store,
            &mut remote,
            &mut writer,
            "/one",
            REPO,
            7,
            queue["version"].as_i64().unwrap(),
            approved(&row)
        )
        .await
        .is_err()
    );
    assert_eq!(
        writer.writes,
        vec![(44, row["head"].as_str().unwrap().to_owned())]
    );
    let notices = reminders(&store, &["/one".to_owned()].into_iter().collect()).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["reason"], "manual");
    let mut merged = open;
    let p = &mut merged["data"]["repository"]["pullRequest"];
    p["state"] = json!("MERGED");
    p["mergeCommit"] = json!({"oid":row["merge"],"parents":{"totalCount":2,"nodes":[{"oid":row["head"]},{"oid":row["base"]}]}});
    let mut wrong = Replay(vec![Ok(merged.clone())]);
    assert!(
        !queue::recheck(&store, &mut wrong, "/one", REPO, 7)
            .await
            .unwrap()
    );
    merged["data"]["repository"]["pullRequest"]["mergeCommit"]["parents"]["nodes"] =
        json!([{"oid":row["base"]},{"oid":row["head"]}]);
    let mut startup = Replay(vec![
        Ok(merged.clone()),
        Ok(merged.clone()),
        Ok(empty()),
        Ok(merged),
    ]);
    recover(
        &store,
        &mut startup,
        &["/one".to_owned()].into_iter().collect(),
    )
    .await
    .unwrap();
    assert!(startup.0.is_empty());
    let board = service::board(&store, "/one").unwrap();
    assert!(board["queue"]["pending"].is_null());
    assert_eq!(board["queue"]["history"][0]["merge"], row["merge"]);
    assert_eq!(board["queue"]["items"][0]["number"], 45);
}

#[tokio::test]
async fn approve_never_writes_on_a_changed_review_account_branch_or_check() {
    let row = receipts()["merges"][9].clone();
    let open = ready_pr(&row);
    for (key, new_value) in [
        ("reviewDecision", json!("CHANGES_REQUESTED")),
        ("baseRefName", json!("other")),
        ("mergeStateStatus", json!("BLOCKED")),
        ("isDraft", json!(true)),
        ("account", json!("other")),
        ("check", json!("FAILURE")),
        ("rollup", json!("PENDING")),
        ("headRef", json!({"target":{"oid":row["base"]}})),
    ] {
        let store = FlockStore::open_in_memory().unwrap();
        register_project(&store, "one");
        let mut changed = open.clone();
        match key {
            "account" => changed["data"]["viewer"]["login"] = new_value,
            "rollup" => {
                changed["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]
                    ["state"] = new_value
            }
            "check" => {
                changed["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"]
                    ["contexts"]["nodes"][0]["conclusion"] = new_value
            }
            _ => changed["data"]["repository"]["pullRequest"][key] = new_value,
        }
        let mut remote = Replay(vec![
            Ok(open.clone()),
            Ok(empty()),
            Ok(open.clone()),
            Ok(changed.clone()),
            Ok(empty()),
            Ok(changed),
            Err("timeout"),
        ]);
        let mut writer = MergeStub {
            writes: vec![],
            response: Err("timeout"),
        };
        refresh(&store, &mut remote, "/one", REPO, 7, 44, None)
            .await
            .unwrap();
        queue::edit(
            &store,
            "/one",
            REPO,
            7,
            0,
            serde_json::from_value(json!({"kind":"add","numbers":[44]})).unwrap(),
        )
        .unwrap();
        assert!(
            queue::approve(
                &store,
                &mut remote,
                &mut writer,
                "/one",
                REPO,
                7,
                1,
                approved(&row)
            )
            .await
            .is_err()
        );
        assert!(writer.writes.is_empty());
    }
}

fn failure_data(row: &Value) -> (Value, Value, Value, Value) {
    let mut pr = ready_pr(row);
    let rollup = &mut pr["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"]["statusCheckRollup"];
    rollup["state"] = json!("FAILURE");
    let check = &mut rollup["contexts"]["nodes"][0];
    check["conclusion"] = json!("FAILURE");
    check["checkSuite"] = json!({"app":{"slug":"github-actions"},"workflowRun":{"databaseId":77}});
    let actions = json!({"total_count":1,"workflow_runs":[{"id":77,"run_attempt":2,"head_sha":row["head"],"name":"CI","status":"completed","conclusion":"failure"}]});
    let jobs = json!({"total_count":1,"jobs":[{"name":"unit tests","run_id":77,"head_sha":row["head"],"conclusion":"failure","check_run_url":format!("https://api.github.com/repos/{REPO}/check-runs/87"),"steps":[{"name":"Run cargo test","conclusion":"failure"}]}]});
    let notes = json!([{"annotation_level":"failure","path":"src/lib.rs","start_line":42,"message":"assertion failed: invalid count"}]);
    (pr, actions, jobs, notes)
}

#[tokio::test]
async fn ci_diagnostics_require_code_evidence_for_the_current_run() {
    let row = receipts()["merges"][9].clone();
    let (pr, actions, jobs, notes) = failure_data(&row);
    let mut remote = Replay(vec![
        Ok(pr.clone()),
        Ok(actions.clone()),
        Ok(jobs.clone()),
        Ok(notes),
        Ok(pr.clone()),
    ]);
    let data =
        serde_json::to_value(observe(&mut remote, REPO, 7, 44, None).await.unwrap()).unwrap();
    assert_eq!(data["failure"]["step"], "Run cargo test");
    assert_eq!(data["failure"]["line"], 42);
    assert_eq!(data["failure"]["path"], "src/lib.rs");
    assert_eq!(data["failure"]["kind"], "code");
    let mut broken = jobs;
    broken["jobs"][0]["steps"][0]["name"] = json!("Set up runner");
    let mut remote = Replay(vec![Ok(pr.clone()), Ok(actions), Ok(broken), Ok(pr)]);
    let data =
        serde_json::to_value(observe(&mut remote, REPO, 7, 44, None).await.unwrap()).unwrap();
    assert_eq!(data["failure"]["kind"], "infrastructure");
}

fn failed_read(row: &Value) -> Replay {
    let (pr, actions, jobs, notes) = failure_data(row);
    Replay(vec![
        Ok(pr.clone()),
        Ok(actions),
        Ok(jobs),
        Ok(notes),
        Ok(pr),
    ])
}

#[tokio::test]
async fn repair_budget_survives_restart_and_hands_off_once_after_two_fixes() {
    use flock_core::{GoalTaskStatus, now_unix_ms};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_str().unwrap();
    let state = crate::state::HubState::new(FlockStore::open(temp.path()).unwrap());
    register_at(&state.store, "workspace", root);
    let mut row = receipts()["merges"][9].clone();
    refresh(
        &state.store,
        &mut failed_read(&row),
        root,
        REPO,
        7,
        44,
        None,
    )
    .await
    .unwrap();
    let start = || {
        serde_json::from_value(json!({"root":root,"repo":REPO,"version":0,"action":{"kind":"repair","number":44,"revision":1,"agent":"dsh"}})).unwrap()
    };
    let mut writer = MergeStub {
        writes: vec![],
        response: Err("timeout"),
    };
    queue::apply(&state, &mut failed_read(&row), &mut writer, start())
        .await
        .unwrap();
    assert!(
        queue::apply(&state, &mut Replay(vec![]), &mut writer, start())
            .await
            .is_err()
    );
    drop(state);
    let state = crate::state::HubState::new(FlockStore::open(temp.path()).unwrap());
    for (index, next) in ["a".repeat(40), "b".repeat(40)].iter().enumerate() {
        let tasks = state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 10)
            .unwrap();
        assert_eq!(tasks.len(), 1);
        let (_, task, _) = &tasks[0];
        assert_eq!(task.assignee_peer, "dsh");
        assert!(task.instruction.contains("src/lib.rs"));
        assert!(task.instruction.contains(row["head"].as_str().unwrap()));
        state
            .store
            .transition_task_and_release_lock(
                &task.id,
                &[GoalTaskStatus::Running],
                GoalTaskStatus::Done,
                Some(format!("FLOCK_FIX {next}")),
                None,
                None,
                false,
                "done",
                "reported",
                now_unix_ms(),
            )
            .unwrap()
            .unwrap();
        let pause = |paused| {
            queue::edit(
                &state.store,
                root,
                REPO,
                7,
                queue::Queue::load(&state.store, 7).unwrap().version,
                queue::Action::Pause { paused },
            )
            .unwrap()
        };
        pause(true);
        queue::tick(&state, &mut Replay(vec![])).await.unwrap();
        pause(false);
        queue::tick(&state, &mut Replay(vec![Err("offline")]))
            .await
            .unwrap();
        let repair = service::board(&state.store, root).unwrap()["queue"]["repairs"][0].clone();
        assert_eq!(repair["phase"], "waiting");
        assert_eq!(repair["attempts"][index]["fix"], *next);
        queue::tick(&state, &mut failed_read(&row)).await.unwrap();
        assert_eq!(
            state.store.list_goal_details(None).unwrap().len(),
            index + 1
        );
        row["head"] = json!(next);
        queue::tick(&state, &mut failed_read(&row)).await.unwrap();
    }
    queue::tick(&state, &mut Replay(vec![])).await.unwrap();
    assert!(writer.writes.is_empty());
    drop(state);
    let store = FlockStore::open(temp.path()).unwrap();
    assert_eq!(store.list_goal_details(None).unwrap().len(), 2);
    let notices = reminders(&store, &service::roots(&store).unwrap()).unwrap();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0]["reason"], "repair_limit");
    assert_eq!(notices[0]["attempts"], 2);
}

#[tokio::test]
async fn replay_nine_explicit_approvals_never_grants_the_next_one() {
    let store = FlockStore::open_in_memory().unwrap();
    register_project(&store, "one");
    let data = receipts();
    let merges = &data["merges"].as_array().unwrap()[..9];
    let numbers: Vec<_> = merges.iter().map(|m| m["pr"].clone()).collect();
    queue::edit(
        &store,
        "/one",
        REPO,
        7,
        0,
        serde_json::from_value(json!({"kind":"add","numbers":numbers})).unwrap(),
    )
    .unwrap();
    let mut writer = MergeStub {
        writes: vec![],
        response: Err("timeout"),
    };
    for (index, row) in merges.iter().enumerate() {
        let n = row["pr"].as_u64().unwrap() as u32;
        let open = ready_pr(row);
        let mut merged = open.clone();
        let p = &mut merged["data"]["repository"]["pullRequest"];
        p["state"] = json!("MERGED");
        p["mergeCommit"] = json!({"oid":row["merge"],"parents":{"totalCount":2,"nodes":[{"oid":row["base"]},{"oid":row["head"]}]}});
        let mut reader = Replay(vec![
            Ok(open.clone()),
            Ok(empty()),
            Ok(open.clone()),
            Ok(open.clone()),
            Ok(empty()),
            Ok(open),
            Ok(merged),
        ]);
        writer.response = Ok(row["merge"].as_str().unwrap().into());
        refresh(&store, &mut reader, "/one", REPO, 7, n, None)
            .await
            .unwrap();
        let version = queue::Queue::load(&store, 7).unwrap().version;
        assert!(
            queue::approve(
                &store,
                &mut reader,
                &mut writer,
                "/one",
                REPO,
                7,
                version,
                approved(row)
            )
            .await
            .unwrap()
        );
        assert!(
            queue::approve(
                &store,
                &mut reader,
                &mut writer,
                "/one",
                REPO,
                7,
                version,
                approved(row)
            )
            .await
            .is_err()
        );
        assert_eq!(writer.writes.len(), index + 1);
        let q = service::board(&store, "/one").unwrap()["queue"].clone();
        assert_eq!(q["items"].as_array().unwrap().len(), 8 - index);
        assert_eq!(q["history"][index]["merge"], row["merge"]);
    }
}

#[tokio::test]
async fn manual_handoff_records_an_unverified_merge_without_unlocking_dependents() {
    let store = FlockStore::open_in_memory().unwrap();
    register_project(&store, "one");
    let state = crate::state::HubState::new(store);
    let row = receipts()["merges"][9].clone();
    let open = ready_pr(&row);
    let op = json!({"id":"lost","root":"/one","at":1,"approval":approved(&row),"response":null,"verified_at":null,"merge":null});
    let payload = json!({"version":0,"items":[{"number":44,"after":null},{"number":45,"after":44}],"paused":false,"pending":op,"history":[]});
    state
        .store
        .github_save_queue("/one", REPO, 7, 0, &payload.to_string(), None)
        .unwrap();
    let request = || {
        serde_json::from_value(
            json!({"root":"/one","repo":REPO,"version":1,"action":{"kind":"handoff","id":"lost"}}),
        )
        .unwrap()
    };
    let mut writer = MergeStub {
        writes: vec![],
        response: Err("timeout"),
    };
    assert!(
        queue::apply(
            &state,
            &mut Replay(vec![Err("offline")]),
            &mut writer,
            request()
        )
        .await
        .is_err()
    );
    queue::apply(&state, &mut Replay(vec![Ok(open)]), &mut writer, request())
        .await
        .unwrap();
    let q = service::board(&state.store, "/one").unwrap()["queue"].clone();
    assert!(q["pending"].is_null());
    assert_eq!(q["paused"], true);
    assert_eq!(q["items"][1]["after"], 44);
    assert_eq!(q["history"][0]["id"], "lost");
    assert!(q["history"][0]["verified_at"].is_null());
    assert_eq!(q["history"][0]["observed"], "OPEN");
    assert!(writer.writes.is_empty());
}

#[tokio::test]
async fn auto_repair_never_follows_an_unreported_head_or_unconfirmed_fix() {
    use flock_core::{GoalTaskStatus, now_unix_ms};
    for summary in [
        "FLOCK_FIX aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "No safe fix available",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_str().unwrap();
        let state = crate::state::HubState::new(FlockStore::open_in_memory().unwrap());
        register_at(&state.store, "workspace", root);
        let mut row = receipts()["merges"][9].clone();
        refresh(
            &state.store,
            &mut failed_read(&row),
            root,
            REPO,
            7,
            44,
            None,
        )
        .await
        .unwrap();
        let start=serde_json::from_value(json!({"root":root,"repo":REPO,"version":0,"action":{"kind":"repair","number":44,"revision":1,"agent":"dsh"}})).unwrap();
        let mut writer = MergeStub {
            writes: vec![],
            response: Err("timeout"),
        };
        queue::apply(&state, &mut failed_read(&row), &mut writer, start)
            .await
            .unwrap();
        let (_, task, _) = state
            .store
            .claim_next_ready_tasks(now_unix_ms(), 1)
            .unwrap()
            .pop()
            .unwrap();
        state
            .store
            .transition_task_and_release_lock(
                &task.id,
                &[GoalTaskStatus::Running],
                GoalTaskStatus::Done,
                Some(summary.into()),
                None,
                None,
                false,
                "done",
                "reported",
                now_unix_ms(),
            )
            .unwrap()
            .unwrap();
        row["head"] = json!("b".repeat(40));
        queue::tick(&state, &mut failed_read(&row)).await.unwrap();
        queue::tick(&state, &mut Replay(vec![])).await.unwrap();
        assert_eq!(state.store.list_goal_details(None).unwrap().len(), 1);
        let notices = reminders(&state.store, &service::roots(&state.store).unwrap()).unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0]["reason"], "repair_manual");
        assert_eq!(notices[0]["attempts"], 1);
    }
}

#[tokio::test]
async fn verified_merge_invalidates_queued_snapshots_before_unlocking_the_next_item() {
    let store = FlockStore::open_in_memory().unwrap();
    register_project(&store, "one");
    track(&store, &[45, 46]).await;
    let row = receipts()["merges"][9].clone();
    let op = json!({"id":"receipt","root":"/one","at":1,"approval":approved(&row),"response":row["merge"],"verified_at":null,"merge":null});
    let payload = json!({"version":0,"items":[{"number":44,"after":null},{"number":45,"after":44}],"paused":false,"pending":op,"history":[]});
    store
        .github_save_queue("/one", REPO, 7, 0, &payload.to_string(), None)
        .unwrap();
    let mut merged = ready_pr(&row);
    let p = &mut merged["data"]["repository"]["pullRequest"];
    p["state"] = json!("MERGED");
    p["mergeCommit"] = json!({"oid":row["merge"],"parents":{"totalCount":2,"nodes":[{"oid":row["base"]},{"oid":row["head"]}]}});
    assert!(
        queue::recheck(&store, &mut Replay(vec![Ok(merged)]), "/one", REPO, 7)
            .await
            .unwrap()
    );
    let board = service::board(&store, "/one").unwrap();
    let rows = board["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter().find(|r| r["number"] == 45).unwrap()["fault"],
        "changed"
    );
    assert!(rows.iter().find(|r| r["number"] == 46).unwrap()["fault"].is_null());
    assert!(board["queue"]["items"][0]["after"].is_null());
}

#[tokio::test]
async fn confirmed_fix_requires_fresh_green_ci_and_cannot_trigger_a_merge() {
    use flock_core::{GoalTaskStatus, now_unix_ms};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_str().unwrap();
    let state = crate::state::HubState::new(FlockStore::open_in_memory().unwrap());
    register_at(&state.store, "workspace", root);
    let mut row = receipts()["merges"][9].clone();
    refresh(
        &state.store,
        &mut failed_read(&row),
        root,
        REPO,
        7,
        44,
        None,
    )
    .await
    .unwrap();
    let start=serde_json::from_value(json!({"root":root,"repo":REPO,"version":0,"action":{"kind":"repair","number":44,"revision":1,"agent":"dsh"}})).unwrap();
    let mut writer = MergeStub {
        writes: vec![],
        response: Err("timeout"),
    };
    queue::apply(&state, &mut failed_read(&row), &mut writer, start)
        .await
        .unwrap();
    let (_, task, _) = state
        .store
        .claim_next_ready_tasks(now_unix_ms(), 1)
        .unwrap()
        .pop()
        .unwrap();
    let fix = "c".repeat(40);
    state
        .store
        .transition_task_and_release_lock(
            &task.id,
            &[GoalTaskStatus::Running],
            GoalTaskStatus::Done,
            Some(format!("FLOCK_FIX {fix}")),
            None,
            None,
            false,
            "done",
            "reported",
            now_unix_ms(),
        )
        .unwrap()
        .unwrap();
    let mut check = ready_pr(&row);
    for phase in ["waiting", "waiting", "passed"] {
        queue::tick(
            &state,
            &mut Replay(vec![Ok(check.clone()), Ok(empty()), Ok(check.clone())]),
        )
        .await
        .unwrap();
        assert_eq!(
            service::board(&state.store, root).unwrap()["queue"]["repairs"][0]["phase"],
            phase
        );
        if row["head"] != fix {
            row["head"] = json!(fix);
            check = detail(&row);
        } else {
            check = ready_pr(&row);
        }
    }
    assert!(
        reminders(&state.store, &service::roots(&state.store).unwrap())
            .unwrap()
            .is_empty()
    );
    assert!(writer.writes.is_empty());
    assert_eq!(state.store.list_goal_details(None).unwrap().len(), 1);
}

#[tokio::test]
async fn queued_prs_are_observed_without_writes_until_paused_or_rate_limited() {
    let store = FlockStore::open_in_memory().unwrap();
    register_project(&store, "one");
    let state = crate::state::HubState::new(store);
    let edit =
        |version, action| queue::edit(&state.store, "/one", REPO, 7, version, action).unwrap();
    edit(
        0,
        queue::Action::Add {
            numbers: vec![44, 45, 46],
        },
    );
    let open = ready_pr(&receipts()["merges"][9]);
    let mut reader = Replay(vec![
        Ok(open.clone()),
        Ok(empty()),
        Ok(open),
        Err("limited"),
    ]);
    queue::tick(&state, &mut reader).await.unwrap();
    assert!(reader.0.is_empty());
    let board = service::board(&state.store, "/one").unwrap();
    assert_eq!(board["rows"].as_array().unwrap().len(), 2);
    assert_eq!(board["queue"]["items"].as_array().unwrap().len(), 3);
    assert!(board["queue"]["pending"].is_null());
    assert!(state.store.list_goal_details(None).unwrap().is_empty());
    edit(1, queue::Action::Pause { paused: true });
    queue::tick(&state, &mut Replay(vec![])).await.unwrap();
}
