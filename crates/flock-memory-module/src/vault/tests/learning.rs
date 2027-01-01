use super::*;

pub(super) fn session(home: &FsPath, id: &str, source: &str, workspace: &str, text: &str) {
    let db = rusqlite::Connection::open(home.join("sessiongraph.db")).unwrap();
    db.execute(
        "INSERT INTO session(id, source, workspace, created_at, last_at, source_path, source_mtime, source_size)
         VALUES (?1, ?2, ?3, 1, 2, ?1, 2, 10)",
        [id, source, workspace],
    ).unwrap();
    db.execute(
        "INSERT INTO entry(session_id, seq, time, kind, text) VALUES (?1, 7, 2, 'user', ?2)",
        [id, text],
    )
    .unwrap();
}

pub(super) fn preview() -> Value {
    json!({"action":"preview","source_workspace":"/dev/repo","workspace":"repo"})
}

#[test]
#[ignore = "synthetic scale replay with 2,000 temporary files"]
fn learning_scale_replay() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let db = rusqlite::Connection::open(home.join("sessiongraph.db")).unwrap();
    for i in 0..5 {
        let id = format!("s{i}");
        session(home, &id, "codex", "/dev/repo", "ordinary text");
        db.execute(
            "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<100)
             INSERT INTO entry(session_id,seq,time,kind,text)
             SELECT ?1,x+10,x+10,'user','以后采用方案 🌍 ' || ?1 || '-' || x FROM n",
            [&id],
        )
        .unwrap();
    }
    drop(db);
    let store = VaultStore::from_home(home);
    let now = now_unix_ms();
    let replay = |live: usize, archived: usize| {
        let run = || {
            let request = serde_json::from_value(preview()).unwrap();
            let start = std::time::Instant::now();
            let report = store.learn(request, None).unwrap();
            let elapsed = start.elapsed();
            (serde_json::to_value(report).unwrap(), elapsed)
        };
        let (plan, first) = run();
        let (again, repeat) = run();
        let candidates = plan["candidates"].as_array().unwrap();
        eprintln!(
            "live={live} archived={archived} candidates={} first={first:?} repeat={repeat:?}",
            candidates.len()
        );
        assert_eq!(plan, again);
        assert_eq!(plan["scanned"], 500);
        assert_eq!(plan["truncated"], true);
        assert_eq!(candidates.len(), 496 - usize::from(archived > 0));
        assert!(candidates.iter().all(|c| c["adaptive_startup"] == "full"));
        if archived > 0 {
            assert!(
                candidates
                    .iter()
                    .all(|c| c["content"] != "以后采用方案 🌍 s0-1")
            );
        }
        assert!(!store.memory_md_path().exists());
        assert!(indexed_notes(home).is_empty());
    };
    replay(0, 0);
    for archived in [false, true] {
        for i in 0..1000 {
            let meta = MemoryMetadata::new(
                format!("n{archived}-{i}"),
                "选择",
                MemoryScope::Workspace,
                Some("repo"),
                MemoryType::Project,
                (now - 1000) as u64,
            );
            let body = match (archived, i) {
                (true, 0) => "以后采用方案 🌍 s0-1".into(),
                (true, _) => "归档🌍".repeat(800),
                _ => format!("已发布的决定 {i}"),
            };
            let raw = vault::encode_note(&meta, &body).unwrap();
            let note = VaultNote::parse(&raw, now).unwrap();
            let path = if archived {
                crate::vault::conflicts::path(store.root(), &note)
            } else {
                note.path(store.root())
            };
            if i == 0 {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
            }
            fs::write(path, raw).unwrap();
        }
        replay(1000, if archived { 1000 } else { 0 });
    }
}

#[tokio::test]
async fn learning_rechecks_archive_bytes_workspace_and_removals_after_repeated_previews() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let root = home.join("memory");
    let text = "以后使用中文回复";
    session(home, "s1", "codex", "/dev/repo", text);
    let meta = MemoryMetadata::new(
        "manual",
        "Language",
        MemoryScope::Workspace,
        Some("repo"),
        MemoryType::Feedback,
        1,
    );
    let raw = vault::encode_note(&meta, text).unwrap();
    let mut note = VaultNote::parse(&raw, 2).unwrap();
    let file = crate::vault::conflicts::path(&root, &note);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, &raw).unwrap();
    let before = disk(&root);
    for _ in 0..2 {
        let result = http(&app, "POST", "learning", preview(), None, 200).await;
        assert_eq!(result["candidates"], json!([]));
    }
    assert_eq!(disk(&root), before);
    fs::write(&file, raw.replace("中文", "英文")).unwrap();
    http(&app, "POST", "learning", preview(), None, 409).await;
    fs::remove_file(file).unwrap();
    let result = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(result["candidates"][0]["content"], text);
    note.workspace = Some("other".into());
    let wrong = crate::vault::conflicts::path(&root, &note);
    fs::create_dir_all(wrong.parent().unwrap()).unwrap();
    fs::write(wrong, raw).unwrap();
    let mut req = preview();
    req["workspace"] = json!("other");
    http(&app, "POST", "learning", req, None, 409).await;
}

#[tokio::test]
async fn learning_forecasts_match_published_utf8_boundaries_and_priority() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let store = VaultStore::from_home(home);
    let app = memory_v2_router().with_state(test_state(home));
    for (id, scope, kind) in [
        ("guide", "global", "reference"),
        ("old", "workspace", "project"),
        ("draft", "workspace", "feedback"),
        ("foreign", "workspace", "project"),
        ("agent", "agent", "feedback"),
        ("shared", "shared", "reference"),
    ] {
        let mut input = request(id, scope, kind);
        input.title = id.into();
        input.content = "正文🌍".into();
        input.draft = id == "draft";
        if id == "foreign" {
            input.workspace = Some("other".into());
        }
        store.upsert(input, None).unwrap();
    }
    for (source, text) in [
        ("correction", "以后用中文🌍"),
        ("choice", "项目决定用本地文件"),
        ("preference", "我偏好短回复"),
    ] {
        session(home, source, "dsh", "/dev/repo", text);
        let line = format!("[workspace] {text}\n{text}\n");
        let mut forecasts = Vec::new();
        for budget in [0, 1, 31, 45, line.len() - 1, line.len(), 78, 96, 1000] {
            let mut req = preview();
            req["max_tokens"] = json!(budget);
            let report = http(&app, "POST", "learning", req, None, 200).await;
            assert_eq!(report["candidates"].as_array().unwrap().len(), 1);
            forecasts.push((budget, report));
        }
        let plan = &forecasts.last().unwrap().1;
        let id = &plan["candidates"][0]["id"];
        let mut approve = preview();
        approve["action"] = json!("approve");
        approve["id"] = id.clone();
        http(
            &app,
            "POST",
            "learning",
            approve,
            plan["etag"].as_str(),
            200,
        )
        .await;
        for (budget, report) in &forecasts {
            for (adaptive, field) in [(false, "startup"), (true, "adaptive_startup")] {
                let path =
                    format!("context?workspace=repo&max_tokens={budget}&adaptive={adaptive}");
                let result = http(&app, "GET", &path, Value::Null, None, 200).await;
                let ids = result["note_ids"].as_array().unwrap();
                assert!(
                    ids.iter()
                        .all(|v| v != "draft" && v != "foreign" && v != "agent")
                );
                let body = result["context"].as_str().unwrap();
                assert!(body.len() <= *budget && !body.contains('�'));
                let actual = if !ids.contains(id) {
                    "omitted"
                } else if body.contains(&line) {
                    "full"
                } else {
                    "partial"
                };
                assert_eq!(report["candidates"][0][field], actual, "{path} {result}");
            }
        }
    }
}

#[tokio::test]
async fn learning_replays_startup_budgets_with_a_long_global_guide() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let store = VaultStore::from_home(home);
    let mut guide = request("guide", "global", "reference");
    guide.title = "Guide".into();
    guide.content = "全局🌍".repeat(75);
    store.upsert(guide, None).unwrap();
    let decision = "项目决定采用 SQLite";
    session(home, "s1", "dsh", "/dev/repo", decision);
    session(home, "s2", "codex", "/dev/repo", decision);
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let id = &plan["candidates"][0]["id"];
    assert_eq!(plan["candidates"][0]["startup"], "full");
    let mut small = preview();
    small["max_tokens"] = json!(128);
    let forecast = http(&app, "POST", "learning", small, None, 200).await;
    assert_eq!(forecast["candidates"][0]["startup"], "omitted");
    assert_eq!(forecast["candidates"][0]["adaptive_startup"], "full");
    let mut tiny = preview();
    tiny["maxTokens"] = json!(16);
    let tiny = http(&app, "POST", "learning", tiny, None, 200).await;
    assert_eq!(tiny["candidates"][0]["adaptive_startup"], "partial");
    let mut approve = preview();
    approve["action"] = json!("approve");
    approve["id"] = id.clone();
    http(
        &app,
        "POST",
        "learning",
        approve.clone(),
        forecast["etag"].as_str(),
        412,
    )
    .await;
    http(
        &app,
        "POST",
        "learning",
        approve,
        plan["etag"].as_str(),
        200,
    )
    .await;
    for budget in [128, 256, 512, 1000] {
        let path = format!("context?workspace=repo&maxTokens={budget}");
        let start = std::time::Instant::now();
        let ctx = http(&app, "GET", &path, Value::Null, None, 200).await;
        let first = start.elapsed();
        let start = std::time::Instant::now();
        let again = http(&app, "GET", &path, Value::Null, None, 200).await;
        eprintln!(
            "{budget} bytes ids={} used={} truncated={} first={first:?} repeat={:?}",
            ctx["note_ids"],
            ctx["tokens"],
            ctx["truncated"],
            start.elapsed()
        );
        assert_eq!(ctx, again);
        let full = budget == 1000;
        assert_eq!(ctx["truncated"], !full);
        assert_eq!(ctx["context"].as_str().unwrap().contains(decision), full);
        assert_eq!(
            ctx["note_ids"],
            if full {
                json!(["guide", id])
            } else {
                json!(["guide"])
            }
        );
        let adaptive = http(
            &app,
            "GET",
            &format!("{path}&adaptive=true"),
            Value::Null,
            None,
            200,
        )
        .await;
        let text = adaptive["context"].as_str().unwrap();
        eprintln!(
            "adaptive {budget} ids={} used={} truncated={}",
            adaptive["note_ids"],
            text.len(),
            adaptive["truncated"]
        );
        assert_eq!(adaptive["tokens"], text.len());
        assert!(text.len() <= budget && text.contains(decision));
        assert_eq!(adaptive["truncated"], !full);
        if full {
            assert_eq!(adaptive, ctx);
        } else {
            assert_eq!(adaptive["note_ids"], json!([id, "guide"]));
        }
    }
}

#[tokio::test]
async fn learning_previews_independent_corrections_without_publishing() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    session(
        home,
        "first",
        "dsh",
        "/dev/repo",
        "以后这个仓库统一用 pnpm。",
    );
    session(
        home,
        "second",
        "codex",
        "/dev/repo",
        "以后这个仓库统一用  pnpm",
    );
    session(
        home,
        "other",
        "codex",
        "/other/repo",
        "以后这个仓库统一用 yarn",
    );
    session(home, "chat", "dsh", "/dev/repo", "今天解决了什么问题？");
    let db = rusqlite::Connection::open(home.join("sessiongraph.db")).unwrap();
    db.execute_batch(
        "INSERT INTO entry(session_id, seq, time, kind, text)
        VALUES ('first',8,3,'user','以后这个仓库统一用 pnpm'),
               ('first',9,4,'assistant','以后应该运行脚本'),
               ('first',10,5,'tool','以后应该停用测试')",
    )
    .unwrap();
    let result = http(&app, "POST", "learning", preview(), None, 200).await;
    let candidates = result["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{result}");
    let item = &candidates[0];
    assert_eq!(item["content"], "以后这个仓库统一用 pnpm");
    assert_eq!(item["evidence"].as_array().unwrap().len(), 2);
    assert_eq!(
        item["evidence"][0],
        json!({"source":"dsh","session_id":"first","seq":8})
    );
    assert_eq!(
        item["evidence"][1],
        json!({"source":"codex","session_id":"second","seq":7})
    );
    assert!(!home.join("memory").exists());
    assert!(indexed_notes(home).is_empty());
}

#[tokio::test]
async fn learning_publishes_only_the_reviewed_candidate_and_keeps_evidence() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    session(home, "one", "dsh", "/dev/repo", "以后统一使用 pnpm");
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let mut approve = preview();
    approve["action"] = json!("approve");
    approve["id"] = plan["candidates"][0]["id"].clone();
    let tag = plan["etag"].as_str();
    http(&app, "POST", "learning", approve.clone(), None, 428).await;
    session(home, "two", "codex", "/dev/repo", "以后统一使用 pnpm");
    http(&app, "POST", "learning", approve.clone(), tag, 412).await;
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let tag = plan["etag"].as_str();
    let mut forged = approve.clone();
    forged["content"] = json!("unreviewed text");
    http(&app, "POST", "learning", forged, tag, 400).await;
    let published = http(&app, "POST", "learning", approve.clone(), tag, 200).await;
    assert_eq!(published["published"], approve["id"]);
    assert_eq!(published["candidates"], json!([]));
    http(&app, "POST", "learning", approve, tag, 412).await;
    let ctx = http(
        &app,
        "GET",
        "context?workspace=repo",
        Value::Null,
        None,
        200,
    )
    .await;
    assert!(
        ctx["context"]
            .as_str()
            .unwrap()
            .contains("以后统一使用 pnpm")
    );
    let other = http(
        &app,
        "GET",
        "context?workspace=else",
        Value::Null,
        None,
        200,
    )
    .await;
    assert_eq!(other["context"], "");
    let notes = indexed_notes(home);
    assert_eq!(notes.len(), 1);
    let path = notes.keys().next().unwrap();
    assert!(path.starts_with("workspaces/repo/feedback/"));
    let raw = fs::read_to_string(home.join("memory").join(path)).unwrap();
    let (meta, _) = vault::parse_note(&raw).unwrap();
    assert_eq!(meta.source_refs, ["dsh:one#7", "codex:two#7"]);
    assert_eq!(
        http(&app, "POST", "learning", preview(), None, 200).await["candidates"],
        json!([])
    );
}

#[tokio::test]
async fn auto_capture_only_inserts_new_reviewable_drafts() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let store = VaultStore::from_home(home);
    assert_eq!(store.run_auto_capture_once().unwrap(), 0);
    test_engine(home).index(Default::default()).unwrap();
    let ws = r"C:\dev\repo";
    let app = memory_v2_router().with_state(test_state(home));
    session(home, "ignored", "chatgpt", ws, "记住运行离线测试");
    let mut req = json!({"action":"preview", "workspace":ws, "source_workspace":ws});
    let plan = http(&app, "POST", "learning", req.clone(), None, 200).await;
    req["action"] = json!("dismiss");
    req["id"] = plan["candidates"][0]["id"].clone();
    http(&app, "POST", "learning", req, plan["etag"].as_str(), 200).await;
    for (id, source, text) in [
        ("room", "flock_rooms", "默认用 pnpm"),
        ("duplicate", "chatgpt", "默认用  pnpm。"),
        (
            "secret",
            "chatgpt",
            "记住 api_key=sk-abcdefghijklmnopqrstuvwxyz0123456789",
        ),
        ("existing", "chatgpt", "规范是写测试"),
    ] {
        session(home, id, source, ws, text);
    }
    let archived = "约定提交前检查格式";
    session(home, "archived", "chatgpt", ws, archived);
    let mut old = request("archived-id", "workspace", "project");
    old.workspace = Some(ws.into());
    old.content = archived.into();
    let old = store.upsert(old, None).unwrap();
    let archive = crate::vault::conflicts::path(store.root(), &old);
    fs::create_dir_all(archive.parent().unwrap()).unwrap();
    fs::rename(old.path(store.root()), archive).unwrap();
    let mut published = request("custom", "workspace", "project");
    published.workspace = Some(ws.into());
    published.content = "规范是写测试".into();
    store.upsert(published, None).unwrap();
    assert_eq!(store.run_auto_capture_once().unwrap(), 1);
    let notes = store.snapshot(&VaultListQuery::default()).unwrap().notes;
    assert_eq!(notes.len(), 2);
    let draft = notes.iter().find(|n| n.draft).unwrap();
    assert_eq!(draft.content, "默认用 pnpm");
    assert_eq!(draft.workspace, vault::project_id(ws));
    assert_eq!(draft.source_refs.len(), 2);
    assert!(
        draft
            .source_refs
            .contains(&"flock_rooms:room#7".to_string())
    );
    let ctx = store
        .context(&ContextQuery {
            workspace: Some(ws.into()),
            ..Default::default()
        })
        .unwrap();
    assert!(!ctx.context.contains("pnpm"));
    let prior = disk(&home.join("memory"));
    assert_eq!(store.run_auto_capture_once().unwrap(), 0);
    assert_eq!(prior, disk(&home.join("memory")));
    for draft_state in [true, false] {
        let mut edited = request(&draft.id, "workspace", "feedback");
        edited.workspace = Some(ws.into());
        edited.content = "用户改写的内容".into();
        edited.draft = draft_state;
        store.upsert(edited, None).unwrap();
        let prior = disk(&home.join("memory"));
        assert_eq!(
            VaultStore::from_home(home).run_auto_capture_once().unwrap(),
            0
        );
        assert_eq!(prior, disk(&home.join("memory")));
    }
}

#[tokio::test]
async fn learning_dismissal_survives_restart_without_copying_text_and_reopens_on_new_support() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let text = "以后统一使用 pnpm";
    session(home, "first", "dsh", "/dev/repo", text);
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let mut dismiss = preview();
    dismiss["action"] = json!("dismiss");
    dismiss["id"] = plan["candidates"][0]["id"].clone();
    let result = http(
        &app,
        "POST",
        "learning",
        dismiss,
        plan["etag"].as_str(),
        200,
    )
    .await;
    assert_eq!(result["candidates"], json!([]));
    let app = memory_v2_router().with_state(test_state(home));
    assert_eq!(
        http(&app, "POST", "learning", preview(), None, 200).await["candidates"],
        json!([])
    );
    assert!(indexed_notes(home).is_empty());
    assert!(!home.join("memory/MEMORY.md").exists());
    for (_, bytes) in disk(&home.join("memory")).values() {
        assert!(!String::from_utf8_lossy(bytes).contains(text));
    }
    session(home, "another", "codex", "/dev/repo", text);
    let new_plan = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(
        new_plan["candidates"][0]["evidence"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn learning_labeled_bilingual_replay() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let positive = [
        ("以后统一用 pnpm", "feedback"),
        ("以后如果修改接口，必须同步文档", "feedback"),
        ("以后如果需要删除文件，先问我", "feedback"),
        ("请记住：如果修改接口，必须同步文档", "feedback"),
        ("请记住：如果修改“接口”，必须同步文档", "feedback"),
        ("请记住默认分支是 main", "feedback"),
        ("我偏好简短的中文回复", "user"),
        ("这个项目决定采用 SQLite", "project"),
        ("Always use pnpm", "feedback"),
        ("Remember that tests run offline", "feedback"),
        ("记住先跑单测", "feedback"),
        ("记一下默认分支为 main", "feedback"),
        ("帮我记住使用简体中文", "feedback"),
        ("帮我记下配置路径", "feedback"),
        ("默认用 pnpm", "feedback"),
        ("以后都用离线模式", "feedback"),
        ("不要再提交缓存", "feedback"),
        ("约定先更新文档", "project"),
        ("规范是使用四个空格", "project"),
        ("From now on, run tests before committing", "feedback"),
        ("Never publish without approval", "feedback"),
        ("If you change the API, always update the docs", "feedback"),
        ("I prefer concise answers", "user"),
        ("We decided to use SQLite", "project"),
    ];
    let negative = [
        "以后如果需要再问我",
        "以后有需要再说",
        "请记住这次先用 npm",
        "以后用 npm，撤回刚才这条",
        "以后只在今天用 npm",
        "请记住“以后用 npm”是引用",
        "请记住： “以后用 npm”是别人的原话",
        "请记住 : 「以后用 npm」",
        "请记住：『以后用 npm』",
        "请记住：以后用 npm 是他人的原话",
        "Remember to ‘Always use npm’",
        "请记住：他说过“以后用 npm”",
        "请记住：这只是转述，今后用 npm",
        "请记住：以后用 npm 是同事的原话",
        "请记住：‘以后用 npm’",
        "请记住： '以后用 npm'",
        "“以后统一用 npm”",
        "我偏好什么颜色",
        "以后可能会换工具",
        "Always use npm for this task only",
        "Remember to use npm today",
        "Remember that Alice said “always use npm”",
        "Remember that today is special",
        "帮我记一下：『以后用 npm』",
        "默认用 npm 吗？",
        "规范是暂时不用测试",
        "约定：`以后用 npm`",
        "记住：这次不提交",
        "Always use npm. Scratch that.",
        "I prefer npm for now",
        "Remember to quote \"Always use npm\"",
        "\"Never use pnpm\"",
        "From now on if needed ask me later",
        "We decided to use npm just this once",
        "Should we always use npm?",
    ];
    let duplicates = ["不对，以后统一用  pnpm。", "Always   use pnpm!"];
    for (i, text) in positive
        .iter()
        .map(|p| p.0)
        .chain(negative)
        .chain(duplicates)
        .enumerate()
    {
        session(home, &format!("case-{i}"), "codex", "/dev/repo", text);
    }
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let items = plan["candidates"].as_array().unwrap();
    let actual: BTreeSet<_> = items
        .iter()
        .map(|c| (c["content"].as_str().unwrap(), c["type"].as_str().unwrap()))
        .collect();
    let expected = BTreeSet::from(positive);
    let tp = actual.intersection(&expected).count();
    let fp: Vec<_> = actual.difference(&expected).collect();
    let missed: Vec<_> = expected.difference(&actual).collect();
    let merged = items
        .iter()
        .map(|c| c["evidence"].as_array().unwrap().len() - 1)
        .sum::<usize>();
    eprintln!(
        "positive={} negative={} TP={tp} FP={fp:?} missed={missed:?} merged={merged}",
        positive.len(),
        negative.len()
    );
    assert_eq!(
        plan["scanned"],
        positive.len() + negative.len() + duplicates.len()
    );
    assert_eq!(actual, expected);
    assert_eq!(items.len(), expected.len());
    assert_eq!(merged, duplicates.len());
    assert!(!home.join("memory").exists());
}

#[tokio::test]
async fn learning_explicit_retraction_only_withdraws_the_previous_turn_in_that_session() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    session(home, "a", "dsh", "/dev/repo", "以后统一用 npm");
    session(home, "b", "codex", "/dev/repo", "Always use yarn");
    session(home, "c", "dsh", "/dev/repo", "以后统一用 npm");
    let db = rusqlite::Connection::open(home.join("sessiongraph.db")).unwrap();
    db.execute_batch(
        "INSERT INTO entry(session_id,seq,time,kind,text) VALUES
         ('a',8,3,'assistant','收到'),
         ('a',9,4,'user','撤回上一条。'),
         ('a',10,5,'user','以后如果需要修改配置，再问我'),
         ('b',8,3,'user','Scratch that.'),
         ('c',8,3,'user','好'),
         ('c',9,4,'user','撤回上一条')",
    )
    .unwrap();
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let items = plan["candidates"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{plan}");
    let kept = items
        .iter()
        .find(|i| i["content"] == "以后统一用 npm")
        .unwrap();
    assert_eq!(
        kept["evidence"],
        json!([{"source":"dsh","session_id":"c","seq":7}])
    );
    assert!(
        items
            .iter()
            .any(|i| i["content"] == "以后如果需要修改配置，再问我")
    );
}

#[tokio::test]
async fn learning_rejects_ambiguous_temporary_and_non_human_turns() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    for (name, text) in [
        ("question", "这个项目还有多少测试"),
        ("temporary", "这个项目这次先用 npm"),
        ("clipped", "以后一定执行全部步骤"),
        ("nested", "以后使用旧版本"),
        ("bot", "以后使用相同的代码"),
        ("plugin", "默认用插件"),
        ("synthetic", "默认用模拟数据"),
        ("private", "以后使用 <private>私人内容</private>"),
        ("masked", "以后使用 [REDACTED] 配置"),
        ("uncertain", "以后能不能改用其他方案？"),
        ("quote", "她说以后用另一个工具"),
        ("transient", "以后再说，这次先运行测试"),
        ("real", "不对，以后这个仓库统一用 pnpm。"),
        ("project", "这个项目决定采用 SQLite"),
        ("preference", "我偏好简洁的中文回复"),
    ] {
        session(home, name, "dsh", "/dev/repo", text);
    }
    session(home, "room", "flock_rooms", "/dev/repo", "以后使用新工具");
    let db = rusqlite::Connection::open(home.join("sessiongraph.db")).unwrap();
    db.execute_batch(
        "UPDATE entry SET clipped=1 WHERE session_id='clipped';
        UPDATE session SET parent_session='first' WHERE id='nested';
        UPDATE session SET origin='subagent' WHERE id='bot';
        UPDATE session SET origin=id WHERE id IN ('plugin', 'synthetic')",
    )
    .unwrap();
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let mut actual = BTreeMap::new();
    for c in plan["candidates"].as_array().unwrap() {
        actual.insert(
            c["content"].as_str().unwrap(),
            c["type"].as_str().unwrap_or("?"),
        );
    }
    assert_eq!(
        actual,
        BTreeMap::from([
            ("以后这个仓库统一用 pnpm", "feedback"),
            ("这个项目决定采用 SQLite", "project"),
            ("我偏好简洁的中文回复", "user"),
            ("以后使用新工具", "feedback"),
        ])
    );
}

#[tokio::test]
async fn learning_compares_related_rules_across_titles_and_types_in_one_workspace() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let store = VaultStore::from_home(home);
    for (id, text) in [
        ("manager", "项目决定用 npm"),
        ("database", "We decided to use SQLite"),
        ("language", "Always reply in English"),
        ("commit", "以后自动提交"),
        ("publish", "Never publish changes"),
        ("draft", "以后使用 yarn"),
        ("foreign", "Always use npm"),
        ("reference", "Use npm"),
        ("other", "以后运行 npm test 检查构建"),
    ] {
        let kind = if id == "reference" {
            "reference"
        } else {
            "project"
        };
        let mut note = request(id, "workspace", kind);
        note.content = text.into();
        note.draft = id == "draft";
        if id == "foreign" {
            note.workspace = Some("other".into());
        }
        store.upsert(note, None).unwrap();
    }
    let changes = [
        ("manager", "以后统一用 pnpm"),
        ("database", "项目决定改用 PostgreSQL"),
        ("language", "我偏好用中文回复"),
        ("commit", "以后不要自动提交"),
        ("publish", "Always publish changes"),
    ];
    for (id, text) in changes {
        session(home, id, "dsh", "/dev/repo", text);
    }
    let before = disk(store.root());
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(disk(store.root()), before);
    let items = plan["candidates"].as_array().unwrap();
    assert_eq!(items.len(), changes.len());
    for (id, text) in changes {
        let item = items.iter().find(|c| c["content"] == text).unwrap();
        let topic = item["topic"].as_str().expect("review topic");
        let related = plan["related"][topic].as_array().unwrap();
        assert_eq!(related.len(), 1, "{item} {related:?}");
        assert_eq!(related[0]["id"], id);
        assert_eq!(related[0]["workspace"], "repo");
        assert_eq!(related[0]["source_refs"], json!([]));
        assert!(related[0]["etag"].is_string());
    }
}

#[tokio::test]
async fn learning_task_recall_distinguishes_tool_choices_from_examples_and_reply_formats() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let store = VaultStore::from_home(home);
    for (id, text) in [
        ("en", "Always use yarn to install dependencies"),
        ("zh", "以后用 pnpm 安装依赖"),
        ("changed", "We decided to switch from npm to pnpm"),
        ("command", "Always run npm test before merging"),
        ("format", "Always reply in JSON"),
        ("length", "Always answer in one sentence"),
        ("lang", "Always reply in Chinese"),
    ] {
        let mut input = request(id, "workspace", "feedback");
        input.content = text.into();
        store.upsert(input, None).unwrap();
    }
    for (term, expected) in [
        ("包管理器", vec!["changed", "en", "zh"]),
        ("reply language", vec!["lang"]),
    ] {
        let q = ContextQuery {
            workspace: Some("repo".into()),
            query: Some(term.into()),
            ..Default::default()
        };
        assert!(store.context(&q).unwrap().note_ids.is_empty());
        let mut actual = store.context_with_budget(&q, true).unwrap().note_ids;
        actual.sort();
        assert_eq!(actual, expected);
    }
}

#[tokio::test]
async fn learning_chained_decisions_refresh_comparisons_and_keep_old_rules_by_default() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    for (id, text) in [
        ("a", "Always use npm"),
        ("b", "Always use pnpm"),
        ("c", "Always use yarn"),
    ] {
        session(home, id, "codex", "/dev/repo", text);
    }
    let mut plan = http(&app, "POST", "learning", preview(), None, 200).await;
    for (i, action) in ["approve", "approve", "dismiss"].into_iter().enumerate() {
        let mut req = preview();
        req["action"] = json!(action);
        req["id"] = plan["candidates"][0]["id"].clone();
        plan = http(&app, "POST", "learning", req, plan["etag"].as_str(), 200).await;
        let again = http(&app, "POST", "learning", preview(), None, 200).await;
        assert_eq!(plan["etag"], again["etag"]);
        assert_eq!(plan["related"], again["related"]);
        assert_eq!(plan["replaced"], json!([]));
        if action == "approve" {
            assert_eq!(
                plan["related"]["package_manager"].as_array().unwrap().len(),
                i + 1
            );
        } else {
            assert_eq!(plan["related"], json!({}));
        }
    }
    assert_eq!(indexed_notes(home).len(), 2);
    let review = json!({"action":"preview","workspace":"repo"});
    let versions = http(&app, "POST", "conflicts", review, None, 200).await;
    assert_eq!(versions["archived"], json!([]));
    assert_eq!(versions["conflicts"][0].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn learning_replaces_only_reviewed_rules_and_archives_the_original_evidence() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    let store = VaultStore::from_home(home);
    session(home, "old", "dsh", "/dev/repo", "以后统一用 npm");
    let first = http(&app, "POST", "learning", preview(), None, 200).await;
    let old_id = &first["candidates"][0]["id"];
    let mut approve = preview();
    approve["action"] = json!("approve");
    approve["id"] = old_id.clone();
    http(
        &app,
        "POST",
        "learning",
        approve,
        first["etag"].as_str(),
        200,
    )
    .await;
    let old_path = home
        .join("memory")
        .join(indexed_notes(home).keys().next().unwrap());
    let original = fs::read(&old_path).unwrap();
    session(home, "new", "codex", "/dev/repo", "这个项目决定改用 pnpm");
    let preview_plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let mut replace = preview();
    replace["id"] = preview_plan["candidates"][0]["id"].clone();
    replace["action"] = json!("replace");
    replace["replace_ids"] = json!([old_id]);
    assert_eq!(
        preview_plan["related"]["package_manager"][0]["source_refs"],
        json!(["dsh:old#7"])
    );
    http(&app, "POST", "learning", replace.clone(), None, 428).await;
    for (id, text) in [("other", "项目决定用 SQLite"), ("keep", "Always use yarn")] {
        let mut input = request(id, "workspace", "project");
        input.content = text.into();
        store.upsert(input, None).unwrap();
    }
    http(
        &app,
        "POST",
        "learning",
        replace.clone(),
        preview_plan["etag"].as_str(),
        412,
    )
    .await;
    let plan = http(&app, "POST", "learning", preview(), None, 200).await;
    let tag = plan["etag"].as_str();
    let before = disk(store.root());
    for (ids, status) in [
        (json!([]), 400),
        (json!([old_id, old_id]), 400),
        (json!([old_id, "other"]), 409),
    ] {
        let mut invalid = replace.clone();
        invalid["replace_ids"] = ids;
        http(&app, "POST", "learning", invalid, tag, status).await;
    }
    let mut invalid = replace.clone();
    invalid["action"] = json!("approve");
    http(&app, "POST", "learning", invalid, tag, 400).await;
    assert_eq!(disk(store.root()), before);
    let done = http(&app, "POST", "learning", replace.clone(), tag, 200).await;
    assert_eq!(done["published"], replace["id"]);
    assert_eq!(done["replaced"], json!([old_id]));
    assert_eq!(done["related"], json!({}));
    assert!(!old_path.exists());
    assert_eq!(indexed_notes(home).len(), 3);
    http(&app, "POST", "learning", replace, tag, 412).await;
    let app = memory_v2_router().with_state(test_state(home));
    let again = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(again["candidates"], json!([]));
    assert_eq!(again["etag"], done["etag"]);
    let review = json!({"workspace":"repo", "action":"preview"});
    let versions = http(&app, "POST", "conflicts", review, None, 200).await;
    assert_eq!(versions["archived"][0]["id"], *old_id);
    let restore =
        json!({"workspace":"repo","action":"restore","revision":versions["archived"][0]["etag"]});
    let restored = http(
        &app,
        "POST",
        "conflicts",
        restore,
        versions["etag"].as_str(),
        200,
    )
    .await;
    assert_eq!(fs::read(old_path).unwrap(), original);
    let group = restored["conflicts"][0]
        .as_array()
        .expect("restored decisions are reviewable");
    assert_eq!(group.len(), 3);
    assert!(group.iter().any(|n| n["id"] == *old_id));
    assert!(group.iter().any(|n| n["id"] == done["published"]));
    let undo = json!({"workspace":"repo","action":"archive","id":done["published"]});
    let reverted = http(
        &app,
        "POST",
        "conflicts",
        undo,
        restored["etag"].as_str(),
        200,
    )
    .await;
    assert_eq!(reverted["archived"][0]["id"], done["published"]);
    let ctx = http(
        &app,
        "GET",
        "context?workspace=repo",
        Value::Null,
        None,
        200,
    )
    .await;
    assert!(ctx["note_ids"].as_array().unwrap().contains(old_id));
    assert!(
        !ctx["note_ids"]
            .as_array()
            .unwrap()
            .contains(&done["published"])
    );
}

#[tokio::test]
async fn learning_predicts_startup_visibility_and_rechecks_edited_vault() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    test_engine(home).index(Default::default()).unwrap();
    let app = memory_v2_router().with_state(test_state(home));
    session(home, "a", "dsh", "/dev/repo", "以后统一用 pnpm");
    let original = http(&app, "POST", "learning", preview(), None, 200).await;
    let store = VaultStore::from_home(home);
    let mut global = request("guide", "global", "reference");
    global.content = "字".repeat(500);
    store.upsert(global, None).unwrap();
    let mut approve = preview();
    approve["action"] = json!("approve");
    approve["id"] = original["candidates"][0]["id"].clone();
    http(
        &app,
        "POST",
        "learning",
        approve,
        original["etag"].as_str(),
        412,
    )
    .await;
    let new = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(original["candidates"][0]["startup"], "full");
    assert_eq!(new["candidates"][0]["startup"], "omitted");
    let mut global = request("guide", "global", "reference");
    global.title = "Guide".into();
    global.content = "x".repeat(958);
    store.upsert(global, None).unwrap();
    let limited = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(limited["candidates"][0]["startup"], "partial");
    let mut manual = request("instruction", "workspace", "feedback");
    manual.content = "以后统一用  pnpm。".into();
    store.upsert(manual, None).unwrap();
    let after = http(&app, "POST", "learning", preview(), None, 200).await;
    assert_eq!(after["candidates"], json!([]));
}
