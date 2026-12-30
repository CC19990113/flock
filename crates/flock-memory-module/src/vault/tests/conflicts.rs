use super::*;

thread_local! {
    static FAIL_DELETE: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn fail_delete(path: &FsPath) -> bool {
    FAIL_DELETE.with_borrow_mut(|target| {
        if target.as_deref() == Some(path) {
            target.take();
            true
        } else {
            false
        }
    })
}

#[test]
fn learning_multi_replace_rolls_back_the_entire_batch_on_last_delete_failure() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let store = VaultStore::from_home(home);
    let mut last = None;
    for (id, text) in [("a", "项目决定用 npm"), ("b", "Always use yarn")] {
        let mut old = request(id, "workspace", "project");
        old.content = text.into();
        last = Some(store.upsert(old, None).unwrap().path(store.root()));
    }
    super::learning::session(home, "update", "dsh", "/dev/repo", "以后统一用 pnpm");
    let learn = |input: Value, tag: Option<&str>| {
        store
            .learn(serde_json::from_value(input).unwrap(), tag)
            .map(|r| serde_json::to_value(r).unwrap())
    };
    let preview = || learn(super::learning::preview(), None).unwrap();
    let plan = preview();
    let tag = plan["etag"].as_str();
    let mut req = super::learning::preview();
    req["action"] = json!("replace");
    req["id"] = plan["candidates"][0]["id"].clone();
    req["replace_ids"] = json!(["a", "b"]);
    let files = || {
        disk(store.root())
            .into_iter()
            .filter(|(path, _)| path.is_file())
            .map(|(path, (_, bytes))| (path, bytes))
            .collect::<BTreeMap<_, _>>()
    };
    let before = files();
    let rows = indexed_notes(home);
    FAIL_DELETE.set(last);
    let error = learn(req.clone(), tag).unwrap_err();
    assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(FAIL_DELETE.take().is_none());
    assert_eq!(files(), before);
    assert_eq!(indexed_notes(home), rows);
    assert_eq!(preview(), plan);
    let result = learn(req, tag).unwrap();
    assert_eq!(result["replaced"], json!(["a", "b"]));
    assert_eq!(indexed_notes(home).len(), 1);
    let report = store
        .review_conflicts(
            serde_json::from_value(json!({"workspace":"repo","action":"preview"})).unwrap(),
            None,
        )
        .unwrap();
    assert_eq!(
        serde_json::to_value(report).unwrap()["archived"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn conflicts_roll_back_archive_and_restore_when_the_final_delete_fails() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let store = VaultStore::from_home(home);
    let mut input = request("a", "workspace", "project");
    input.title = "Language".into();
    let first = store.upsert(input.clone(), None).unwrap();
    input.id = "b".into();
    input.content = "Use English".into();
    store.upsert(input, None).unwrap();
    let review = |req: Value, tag: Option<&str>| {
        store
            .review_conflicts(serde_json::from_value(req).unwrap(), tag)
            .map(|report| serde_json::to_value(report).unwrap())
    };
    let preview = || review(json!({"workspace":"repo", "action":"preview"}), None).unwrap();
    let files = || {
        disk(store.root())
            .into_iter()
            .filter(|(path, _)| path.is_file())
            .map(|(path, (_, bytes))| (path, bytes))
            .collect::<BTreeMap<_, _>>()
    };
    let archive = json!({"workspace":"repo","action":"archive","id":"a"});
    let restore = json!({"workspace":"repo","action":"restore","revision":first.etag});
    for (action, deletion) in [
        (archive, first.path(store.root())),
        (restore, crate::vault::conflicts::path(store.root(), &first)),
    ] {
        let plan = preview();
        let tag = plan["etag"].as_str();
        let prior_files = files();
        let prior_rows = indexed_notes(home);
        FAIL_DELETE.set(Some(deletion));
        let error = review(action.clone(), tag).unwrap_err();
        assert_eq!(error.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(FAIL_DELETE.take().is_none());
        assert_eq!(files(), prior_files);
        assert_eq!(indexed_notes(home), prior_rows);
        assert_eq!(preview(), plan);
        assert_eq!(review(action, tag).unwrap(), preview());
    }
    assert_eq!(indexed_notes(home).len(), 2);
}

#[tokio::test]
async fn conflicts_refuse_corrupt_archives_without_touching_the_vault() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let store = VaultStore::from_home(home);
    let mut first = request("first", "workspace", "project");
    first.title = "Storage".into();
    let a = store.upsert(first.clone(), None).unwrap();
    first.id = "second".into();
    first.content = "updated".into();
    store.upsert(first, None).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let req = json!({"workspace":"repo","action":"preview"});
    let plan = http(&app, "POST", "conflicts", req.clone(), None, 200).await;
    let path = crate::vault::conflicts::path(store.root(), &a);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "changed").unwrap();
    let before = disk(home);
    let archive = json!({"workspace":"repo","action":"archive","id":"first"});
    http(
        &app,
        "POST",
        "conflicts",
        archive,
        plan["etag"].as_str(),
        409,
    )
    .await;
    assert_eq!(disk(home), before);
    assert_eq!(snapshot(&store).total, 2);
}

#[tokio::test]
async fn conflicts_preserve_consolidated_learning_and_suppress_relearning() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let store = VaultStore::from_home(home);
    let text = "项目决定采用 SQLite";
    super::learning::session(home, "choice", "dsh", "/dev/repo", text);
    let preview = super::learning::preview();
    let plan = http(&app, "POST", "learning", preview.clone(), None, 200).await;
    let mut approve = preview.clone();
    approve["id"] = plan["candidates"][0]["id"].clone();
    approve["action"] = json!("approve");
    http(
        &app,
        "POST",
        "learning",
        approve,
        plan["etag"].as_str(),
        200,
    )
    .await;
    let mut edited = request("replacement", "workspace", "project");
    edited.title = text.into();
    edited.content = "项目决定改用内存存储".into();
    store.upsert(edited, None).unwrap();
    let before = disk(home);
    let dry = http(
        &app,
        "POST",
        "vault/consolidate",
        json!({"dry_run":true}),
        None,
        200,
    )
    .await;
    assert_eq!(disk(home), before);
    assert!(
        dry["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("archive"))
    );
    let done = http(
        &app,
        "POST",
        "vault/consolidate",
        json!({}),
        dry["etag"].as_str(),
        200,
    )
    .await;
    assert_eq!(done["removed"], 1);
    let review = http(
        &app,
        "POST",
        "conflicts",
        json!({"workspace":"repo","action":"preview"}),
        None,
        200,
    )
    .await;
    assert_eq!(review["archived"][0]["content"], text);
    assert_eq!(
        http(&app, "POST", "learning", preview, None, 200).await["candidates"],
        json!([])
    );
    assert_eq!(indexed_notes(home).len(), 1);
}

#[tokio::test]
async fn conflicts_require_review_and_restore_the_original_revision_without_overwriting() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let store = VaultStore::from_home(home);
    let preview = json!({"workspace":"repo","action":"preview"});
    for (id, workspace, kind, draft) in [
        ("first", "repo", "project", false),
        ("second", "repo", "project", false),
        ("draft", "repo", "project", true),
        ("unrelated", "repo", "user", false),
        ("first", "other", "project", false),
    ] {
        let mut req = request(id, "workspace", kind);
        req.workspace = Some(workspace.into());
        req.title = "Storage".into();
        req.content = format!("{workspace} {id}");
        req.draft = draft;
        store.upsert(req, None).unwrap();
    }
    let file = store.root().join("workspaces/repo/project/first.md");
    let original = fs::read(&file).unwrap();
    let before = disk(home);
    let plan = http(&app, "POST", "conflicts", preview.clone(), None, 200).await;
    assert_eq!(before, disk(home));
    let group = plan["conflicts"][0].as_array().unwrap();
    assert_eq!(group.len(), 2);
    assert_eq!(plan["conflicts"].as_array().unwrap().len(), 1);
    assert!(
        group
            .iter()
            .all(|n| n["workspace"] == "repo" && n["type"] == "project" && n["draft"] == false)
    );
    let tag = plan["etag"].as_str();
    let archive = json!({"workspace":"repo","action":"archive","id":"first"});
    http(&app, "POST", "conflicts", archive.clone(), None, 428).await;
    let invalid = json!({"workspace":"repo","action":"archive","id":"unrelated"});
    http(&app, "POST", "conflicts", invalid, tag, 409).await;
    store
        .upsert(request("guide", "global", "reference"), None)
        .unwrap();
    http(&app, "POST", "conflicts", archive.clone(), tag, 412).await;
    let plan = http(&app, "POST", "conflicts", preview.clone(), None, 200).await;
    let saved = http(
        &app,
        "POST",
        "conflicts",
        archive,
        plan["etag"].as_str(),
        200,
    )
    .await;
    assert_eq!(saved["conflicts"], json!([]));
    assert_eq!(saved["archived"][0]["content"], "repo first");
    assert!(!file.exists());
    assert!(!indexed_notes(home).contains_key("workspaces/repo/project/first.md"));
    let q = ContextQuery {
        workspace: Some("repo".into()),
        ..Default::default()
    };
    assert!(!store.context(&q).unwrap().context.contains("repo first"));
    assert!(store.context(&q).unwrap().context.contains("repo second"));
    let app = memory_v2_router().with_state(test_state(home));
    assert_eq!(
        http(&app, "POST", "conflicts", preview.clone(), None, 200).await["etag"],
        saved["etag"]
    );
    let restore =
        json!({"workspace":"repo","action":"restore","revision":saved["archived"][0]["etag"]});
    store
        .upsert(request("first", "workspace", "project"), None)
        .unwrap();
    http(
        &app,
        "POST",
        "conflicts",
        restore.clone(),
        saved["etag"].as_str(),
        412,
    )
    .await;
    let occupied = http(&app, "POST", "conflicts", preview.clone(), None, 200).await;
    http(
        &app,
        "POST",
        "conflicts",
        restore.clone(),
        occupied["etag"].as_str(),
        409,
    )
    .await;
    store
        .delete_with_snapshot("first", Some(("workspace", Some("repo"))), None)
        .unwrap();
    let current = http(&app, "POST", "conflicts", preview, None, 200).await;
    let done = http(
        &app,
        "POST",
        "conflicts",
        restore,
        current["etag"].as_str(),
        200,
    )
    .await;
    assert_eq!(done["archived"], json!([]));
    assert_eq!(fs::read(file).unwrap(), original);
    assert!(indexed_notes(home).contains_key("workspaces/repo/project/first.md"));
    assert!(indexed_notes(home).contains_key("workspaces/other/project/first.md"));
    assert!(store.context(&q).unwrap().context.contains("repo first"));
}
