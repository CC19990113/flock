use super::*;
use crate::auth::AuthRole;
use axum::{Json, extract::FromRequest, http::StatusCode};
use serde_json::json;

async fn request(
    role: AuthRole,
    query: Option<String>,
    data: serde_json::Value,
) -> Result<Ids, StatusCode> {
    let req = axum::http::Request::post("/api/v1/worktrees/conflicts")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(data.to_string()))
        .unwrap();
    validate(role, query, Json::<Ids>::from_request(req, &()).await)
}

#[tokio::test]
async fn local_roles_and_only_two_distinct_ids() {
    let ids = json!({"left_id": "wt-left", "right_id": "wt-right"});
    for role in [AuthRole::Admin, AuthRole::Peer] {
        assert!(request(role, None, ids.clone()).await.is_ok());
    }
    assert_eq!(
        request(AuthRole::Federation, None, ids.clone()).await.err(),
        Some(StatusCode::FORBIDDEN)
    );
    for extra in [
        "path",
        "repo_root",
        "branch",
        "left_path",
        "right_branch",
        "room_id",
        "limits",
    ] {
        let mut body = ids.clone();
        body[extra] = json!("override");
        assert_eq!(
            request(AuthRole::Peer, None, body).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }
    assert_eq!(
        request(AuthRole::Peer, Some("path=override".into()), ids)
            .await
            .err(),
        Some(StatusCode::BAD_REQUEST)
    );
    for invalid in [
        json!({}),
        json!({"left_id":"same","right_id":"same"}),
        json!({"left_id":" ","right_id":"right"}),
        json!({"left_id":1,"right_id":"right"}),
    ] {
        assert_eq!(
            request(AuthRole::Admin, None, invalid).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }
}

use flock_core::{WorktreeCowBackend, WorktreeRecord};
use flock_store::FlockStore;
use flock_worktree::conflicts::ConflictRisk;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git(at: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(at)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Flock Test",
            "-c",
            "user.email=test@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "fixture git {} failed", args[0]);
    String::from_utf8(out.stdout).unwrap().trim_end().into()
}

struct Pair {
    _tmp: tempfile::TempDir,
    store: FlockStore,
    left: WorktreeRecord,
    right: WorktreeRecord,
}

impl Pair {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let store = FlockStore::open_in_memory().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "--template=", "-b", "main"]);
        fs::write(root.join("shared"), "base\n").unwrap();
        git(&root, &["add", "shared"]);
        git(&root, &["commit", "-qm", "fixture"]);
        let add = |name: &str| {
            let dir = tmp.path().join(name);
            git(
                &root,
                &["worktree", "add", "-qb", name, dir.to_str().unwrap()],
            );
            let record = WorktreeRecord {
                id: format!("wt-{name}"),
                name: name.into(),
                branch: name.into(),
                repo_root: root.to_str().unwrap().into(),
                path: dir.to_str().unwrap().into(),
                room_id: Some(format!("room-{name}")),
                goal_id: None,
                session_id: None,
                base_ref: "main".into(),
                cow_backend: WorktreeCowBackend::FallbackCopy,
                sparse_paths: vec![],
                artifacts: vec![],
                created_at: 1,
                last_used_at: 2,
                ttl_secs: None,
            };
            let admin = PathBuf::from(git(&dir, &["rev-parse", "--absolute-git-dir"]));
            let mut info = serde_json::to_value(&record).unwrap();
            info["managed_id"] = json!(record.id);
            info["disk"] = json!({"logical_bytes":0,"physical_bytes":0,"estimated_saved_bytes":0});
            fs::write(
                admin.join("flock-worktree.json"),
                serde_json::to_vec(&info).unwrap(),
            )
            .unwrap();
            fs::write(dir.join("shared"), format!("{name} line\n")).unwrap();
            store.upsert_worktree(&record).unwrap();
            record
        };
        let left = add("left");
        let right = add("right");
        Self {
            _tmp: tmp,
            store,
            left,
            right,
        }
    }

    fn ids(&self) -> Ids {
        Ids {
            left_id: self.left.id.clone(),
            right_id: self.right.id.clone(),
        }
    }
}

#[tokio::test]
async fn only_registered_pair_returns_report_without_touching_registry() {
    let pair = Pair::new();
    let store = pair.store.clone();
    let ids = pair.ids();
    let report = limited(move || scan(&store, ids)).await.unwrap();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.left.worktree_id, pair.left.id);
    assert_eq!(report.right.room_id, pair.right.room_id);
    assert_eq!(report.files[0].path, "shared");
    assert_eq!(report.files[0].risk, ConflictRisk::Confirmed);
    let json = serde_json::to_string(&report).unwrap();
    assert!(!json.contains("left line") && !json.contains(&pair.left.path));
    for record in [&pair.left, &pair.right] {
        assert_eq!(
            pair.store.get_worktree(&record.id).unwrap().as_ref(),
            Some(record)
        );
    }
    let by_name = Ids {
        left_id: pair.left.name.clone(),
        ..pair.ids()
    };
    assert_eq!(
        scan(&pair.store, by_name).err(),
        Some(StatusCode::NOT_FOUND)
    );
}

#[test]
fn mismatched_checkout_never_produces_a_report() {
    let pair = Pair::new();
    let changed = |right: &WorktreeRecord| {
        pair.store.upsert_worktree(right).unwrap();
        assert_eq!(
            scan(&pair.store, pair.ids()).err(),
            Some(StatusCode::CONFLICT)
        );
    };
    let other = Pair::new();
    changed(&other.right);
    changed(&WorktreeRecord {
        repo_root: pair.left.repo_root.clone(),
        ..other.right.clone()
    });
    let dir = Path::new(&pair.right.path);
    git(dir, &["switch", "-c", "other"]);
    changed(&pair.right);
    git(dir, &["switch", "right"]);
    let admin = PathBuf::from(git(dir, &["rev-parse", "--absolute-git-dir"]));
    let meta = admin.join("flock-worktree.json");
    let mut info: serde_json::Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
    info["managed_id"] = json!("wt-replaced");
    fs::write(&meta, serde_json::to_vec(&info).unwrap()).unwrap();
    changed(&pair.right);
    fs::remove_file(&meta).unwrap();
    changed(&pair.right);
    changed(&WorktreeRecord {
        path: "https://invalid.example/worktree".into(),
        ..pair.right.clone()
    });
    changed(&WorktreeRecord {
        path: "//remote/share".into(),
        ..pair.right.clone()
    });
}

#[test]
fn forged_registry_root_and_stale_git_backlink_are_rejected() {
    let pair = Pair::new();
    let other = Pair::new();
    for row in [&pair.left, &pair.right] {
        pair.store
            .upsert_worktree(&WorktreeRecord {
                repo_root: other.left.repo_root.clone(),
                ..row.clone()
            })
            .unwrap();
    }
    assert_eq!(
        scan(&pair.store, pair.ids()).err(),
        Some(StatusCode::CONFLICT)
    );
    for row in [&pair.left, &pair.right] {
        pair.store.upsert_worktree(row).unwrap();
    }
    let dir = Path::new(&pair.right.path);
    let admin = PathBuf::from(git(dir, &["rev-parse", "--absolute-git-dir"]));
    fs::write(admin.join("gitdir"), pair.left.path.as_bytes()).unwrap();
    assert_eq!(
        scan(&pair.store, pair.ids()).err(),
        Some(StatusCode::CONFLICT)
    );
}

#[tokio::test]
async fn timeout_does_not_free_capacity_for_a_still_running_job() {
    static ONE: Semaphore = Semaphore::const_new(1);
    let (release, wait) = std::sync::mpsc::channel();
    let result = run_bounded(&ONE, Duration::from_millis(25), move || {
        let _ = wait.recv_timeout(Duration::from_secs(2));
        Err(StatusCode::CONFLICT)
    })
    .await;
    assert_eq!(result.err(), Some(StatusCode::GATEWAY_TIMEOUT));
    let busy = run_bounded(&ONE, Duration::from_secs(1), || Err(StatusCode::CONFLICT)).await;
    assert_eq!(busy.err(), Some(StatusCode::TOO_MANY_REQUESTS));
    release.send(()).unwrap();
    let returned = tokio::time::timeout(Duration::from_secs(2), ONE.acquire()).await;
    assert!(matches!(returned, Ok(Ok(_))));
}

#[tokio::test]
async fn ids_cannot_embed_paths_or_remote_locators() {
    for invalid in [
        "/outside",
        "../dir",
        "a/b",
        r"\\server\share",
        "node:wt",
        "file:///repo",
    ] {
        let data = json!({"left_id":invalid,"right_id":"wt-right"});
        assert_eq!(
            request(AuthRole::Peer, None, data).await.err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }
}
