use flock_worktree::*;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end()
        .to_string()
}

struct Repo {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let canon = tmp.path().canonicalize().unwrap();
        let canon = {
            #[cfg(windows)]
            {
                let s = canon.to_string_lossy();
                if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
                    PathBuf::from(format!(r"\\{unc}"))
                } else if let Some(rest) = s.strip_prefix(r"\\?\") {
                    PathBuf::from(rest)
                } else {
                    canon
                }
            }
            #[cfg(not(windows))]
            {
                canon
            }
        };
        let root = canon.join("repo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-b", "main"]);
        for (key, value) in [
            ("user.name", "Worktree Test"),
            ("user.email", "test@example.org"),
            ("commit.gpgSign", "false"),
            ("core.hooksPath", ".git/no-hooks"),
            ("core.excludesFile", ".git/no-excludes"),
        ] {
            git(&root, &["config", key, value]);
        }
        fs::write(root.join("tracked"), "base").unwrap();
        fs::write(root.join(".gitignore"), "target/\nnode_modules/\n").unwrap();
        commit(&root, "initial");
        Self { _tmp: tmp, root }
    }
    fn request(&self, name: &str) -> CreateWorktreeRequest {
        CreateWorktreeRequest {
            repo_root: self.root.clone(),
            name: name.into(),
            ..Default::default()
        }
    }
}

fn commit(dir: &Path, message: &str) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-m", message]);
}

#[test]
fn checkout_is_clean_despite_staged_and_unstaged_changes() {
    let repo = Repo::new();
    let root = &repo.root;
    for path in ["old 名", "staged", "missing", "unchanged", "hidden"] {
        fs::write(root.join(path), "old").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("tracked", root.join("link")).unwrap();
    commit(root, "files");
    git(root, &["mv", "old 名", "new name"]);
    fs::write(root.join("staged"), "staged changes").unwrap();
    fs::write(root.join("addition"), "staged addition").unwrap();
    git(root, &["add", "staged", "addition"]);
    git(root, &["update-index", "--assume-unchanged", "hidden"]);
    fs::write(root.join("hidden"), "private").unwrap();
    fs::write(root.join("tracked"), "private").unwrap();
    fs::write(root.join("untracked"), "private").unwrap();
    fs::remove_file(root.join("missing")).unwrap();
    let before = git(root, &["status", "--porcelain"]);
    let info = create_worktree(repo.request("trial")).unwrap();
    let wt = &info.path;
    assert_eq!(
        wt,
        &root.parent().unwrap().join(".flock-worktrees/repo/trial")
    );
    assert_eq!(info.branch, git(wt, &["branch", "--show-current"]));
    assert_eq!(info.base_ref, "main");
    assert_eq!(git(wt, &["status", "--porcelain"]), "");
    assert_eq!(fs::read(wt.join("tracked")).unwrap(), b"base");
    for path in ["old 名", "staged", "missing", "unchanged", "hidden"] {
        assert_eq!(fs::read(wt.join(path)).unwrap(), b"old");
    }
    for path in ["addition", "new name", "untracked"] {
        assert!(!wt.join(path).exists());
    }
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(wt.join("link")).unwrap(),
        Path::new("tracked")
    );
    #[cfg(target_os = "macos")]
    assert_eq!(info.cow_backend, WorktreeCowBackend::ApfsClonefile);
    assert_eq!(git(root, &["status", "--porcelain"]), before);
    assert_eq!(fs::read(root.join("tracked")).unwrap(), b"private");
    assert_eq!(
        serde_json::from_str::<WorktreeInfo>(&serde_json::to_string(&info).unwrap()).unwrap(),
        info
    );
}

#[test]
fn configured_base_and_custom_destination_use_the_requested_commit() {
    let repo = Repo::new();
    let root = &repo.root;
    git(root, &["branch", "release"]);
    fs::write(root.join("tracked"), "later").unwrap();
    fs::write(root.join("later"), "new").unwrap();
    commit(root, "advance");
    fs::write(root.join(".flock-worktree.toml"), "base_ref = 'release'\n").unwrap();
    let path = root.parent().unwrap().join("custom path");
    let mut req = repo.request("custom");
    req.path = Some(path.clone());
    req.branch = Some("feature/custom".into());
    let wt = create_worktree(&req).unwrap();
    assert_eq!(wt.path, path);
    assert_eq!(wt.base_ref, "release");
    assert_eq!(git(&path, &["branch", "--show-current"]), "feature/custom");
    assert_eq!(fs::read(path.join("tracked")).unwrap(), b"base");
    assert!(!path.join("later").exists());
    assert!(create_worktree(&req).is_err());
    req.path = None;
    assert!(create_worktree(&req).is_err());
    assert_eq!(git(&path, &["status", "--porcelain"]), "");
}

#[test]
fn artifacts_are_independent_and_follow_the_config() {
    let repo = Repo::new();
    let root = &repo.root;
    let files = [
        "target/test.bin",
        "apps/ui/node_modules/pkg/index.js",
        "packages/lib/node_modules/dep",
        "node_modules/item",
        "dist/build",
        "out/test",
    ];
    for rel in files {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "original").unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(".", root.join("apps/ui/node_modules/loop")).unwrap();
    fs::File::create(root.join("packages/lib/node_modules/sparse"))
        .unwrap()
        .set_len(1024 * 1024)
        .unwrap();
    fs::write(
        root.join(".flock-worktree.toml"),
        "artifact_mode='cow'\n[artifacts]\nnode_modules='symlink'\ndist='skip'\nout='shared'\n",
    )
    .unwrap();
    let wt = create_worktree(repo.request("artifacts")).unwrap();
    assert_eq!(wt.artifacts.len(), 6);
    assert_eq!(wt.disk, cow::disk_usage(&wt.path).unwrap());
    for record in &wt.artifacts {
        use WorktreeArtifactMode::*;
        let usage = match record.mode {
            Cow => cow::disk_usage(&wt.path.join(&record.rel_path)).unwrap(),
            Shared | Symlink => cow::disk_usage(&root.join(&record.rel_path)).unwrap(),
            Skip => WorktreeDiskUsage::default(),
        };
        assert_eq!(
            record.logical_bytes, usage.logical_bytes,
            "{}",
            record.rel_path
        );
        assert_eq!(
            record.physical_bytes, usage.physical_bytes,
            "{}",
            record.rel_path
        );
    }
    for rel in &files[..3] {
        assert_eq!(fs::read(wt.path.join(rel)).unwrap(), b"original");
        fs::write(wt.path.join(rel), "changed").unwrap();
        assert_eq!(fs::read(root.join(rel)).unwrap(), b"original");
    }
    let normalize_link = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.strip_prefix("//?/").unwrap_or(&s);
        let s = s.strip_prefix("Global/").unwrap_or(s);
        s.to_string()
    };
    assert_eq!(
        normalize_link(&fs::read_link(wt.path.join("node_modules")).unwrap()),
        normalize_link(&root.join("node_modules"))
    );
    for rel in ["dist", "out"] {
        assert!(!wt.path.join(rel).exists());
    }
    let record = |name| wt.artifacts.iter().find(|r| r.rel_path == name).unwrap();
    assert_eq!(record("target").logical_bytes, 8);
    assert_eq!(record("out").mode, WorktreeArtifactMode::Shared);
    assert_eq!(record("dist").mode, WorktreeArtifactMode::Skip);
    assert_eq!(record("node_modules").mode, WorktreeArtifactMode::Symlink);
    let mut req = repo.request("no-artifacts");
    req.no_artifacts = true;
    let wt = create_worktree(req).unwrap();
    assert!(wt.artifacts.is_empty());
    assert_eq!(wt.disk, cow::disk_usage(&wt.path).unwrap());
    for rel in files {
        assert!(!wt.path.join(rel).exists());
    }
}

#[test]
fn sparse_checkout_selects_literal_files_and_directories() {
    let repo = Repo::new();
    let root = &repo.root;
    for name in [
        "one/a",
        "one/sub/b",
        "two/file [1]",
        "two/file 1",
        "two/other",
        "three/c",
    ] {
        fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
        fs::write(root.join(name), name).unwrap();
    }
    commit(root, "sparse files");
    fs::write(root.join("one/a"), "private").unwrap();
    let mut req = repo.request("sparse");
    req.sparse_paths = vec!["one".into(), "two/file [1]".into()];
    let wt = create_worktree(&req).unwrap();
    for name in ["one/a", "one/sub/b", "two/file [1]"] {
        assert_eq!(fs::read_to_string(wt.path.join(name)).unwrap(), name);
    }
    for name in ["tracked", "two/file 1", "two/other", "three"] {
        assert!(!wt.path.join(name).exists(), "{name}");
    }
    assert_eq!(git(&wt.path, &["status", "--porcelain"]), "");
    req.name = "bad".into();
    req.sparse_paths = vec!["../outside".into()];
    assert!(create_worktree(req).is_err());
    assert!(!git(root, &["branch", "--list"]).contains("flock/bad"));
}

#[test]
fn tracked_artifacts_are_never_copied_as_build_output() {
    let repo = Repo::new();
    let root = &repo.root;
    fs::create_dir(root.join("dist")).unwrap();
    fs::write(root.join("dist/app"), "committed").unwrap();
    commit(root, "dist");
    fs::write(root.join("dist/app"), "private").unwrap();
    fs::write(root.join("dist/untracked"), "local").unwrap();
    let wt = create_worktree(repo.request("tracked-output")).unwrap();
    assert_eq!(wt.artifacts[0].mode, WorktreeArtifactMode::Skip);
    assert_eq!(fs::read(wt.path.join("dist/app")).unwrap(), b"committed");
    assert!(!wt.path.join("dist/untracked").exists());
}

#[cfg(unix)]
#[test]
fn artifact_cannot_write_through_a_base_symlink_and_setup_rolls_back() {
    let repo = Repo::new();
    let root = &repo.root;
    std::os::unix::fs::symlink(root, root.join("apps")).unwrap();
    commit(root, "link");
    fs::remove_file(root.join("apps")).unwrap();
    fs::create_dir_all(root.join("apps/ui/node_modules")).unwrap();
    let before = git(root, &["worktree", "list", "--porcelain"]);
    assert!(create_worktree(repo.request("unsafe")).is_err());
    assert!(!root.join("ui").exists());
    assert_eq!(git(root, &["worktree", "list", "--porcelain"]), before);
    assert!(git(root, &["branch", "--list", "flock/unsafe"]).is_empty());
}

#[test]
fn inspect_reports_disk_status_and_branch_ancestry() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("inspect")).unwrap();
    let missing = inspect_worktree(wt.path.join("absent"), None).unwrap();
    assert!(!missing.exists);
    let state = inspect_worktree(&wt.path, Some("main")).unwrap();
    assert!(state.exists && state.is_merged && !state.dirty);
    assert_eq!(state.current_branch.as_ref(), Some(&wt.branch));
    assert_eq!(
        state.head_oid.unwrap(),
        git(&repo.root, &["rev-parse", "HEAD"])
    );
    assert_eq!(state.disk, wt.disk);
    assert!(state.disk.logical_bytes > 0);
    fs::write(wt.path.join("untracked"), "new").unwrap();
    assert!(inspect_worktree(&wt.path, None).unwrap().dirty);
    commit(&wt.path, "change");
    let state = inspect_worktree(&wt.path, "HEAD").unwrap();
    assert!(!state.is_merged && !state.dirty);
    assert!(state.disk.logical_bytes > wt.disk.logical_bytes);
    fs::write(wt.path.join("tracked"), "change").unwrap();
    assert!(inspect_worktree(&wt.path, None).unwrap().dirty);
    assert!(inspect_worktree(&wt.path, "invalid-ref").is_err());
}

#[test]
fn fast_forward_merge_and_non_fast_forward_failure() {
    let repo = Repo::new();
    let first = create_worktree(repo.request("first")).unwrap();
    let second = create_worktree(repo.request("second")).unwrap();
    fs::write(first.path.join("a"), "first").unwrap();
    commit(&first.path, "first change");
    fs::write(second.path.join("b"), "second").unwrap();
    commit(&second.path, "second change");
    let merged = merge_worktree(&first.path, "main", true).unwrap();
    assert!(merged.merged);
    assert_eq!(merged.into_branch, "main");
    assert_eq!(merged.head_oid, git(&first.path, &["rev-parse", "HEAD"]));
    assert!(inspect_worktree(&first.path, None).unwrap().is_merged);
    assert!(merge_worktree(&second.path, "main", true).is_err());
    assert_eq!(git(&repo.root, &["rev-parse", "HEAD"]), merged.head_oid);
    assert!(!repo.root.join("b").exists());
    let merged = merge_worktree(&second.path, "main", false).unwrap();
    assert_eq!(git(&repo.root, &["rev-parse", "HEAD"]), merged.head_oid);
    assert_eq!(fs::read(repo.root.join("b")).unwrap(), b"second");
}

#[test]
fn merge_refuses_dirty_target_and_aborts_conflicts() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("conflict")).unwrap();
    fs::write(wt.path.join("tracked"), "topic").unwrap();
    commit(&wt.path, "topic change");
    fs::write(repo.root.join("tracked"), "mine").unwrap();
    assert!(merge_worktree(&wt.path, "main", false).is_err());
    assert_eq!(fs::read(repo.root.join("tracked")).unwrap(), b"mine");
    commit(&repo.root, "main change");
    assert!(merge_worktree(&wt.path, "main", false).is_err());
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), "");
    assert_eq!(fs::read(repo.root.join("tracked")).unwrap(), b"mine");
    assert!(!repo.root.join(".git/MERGE_HEAD").exists());
}

#[test]
fn merge_into_unchecked_branch_does_not_switch_main() {
    let repo = Repo::new();
    git(&repo.root, &["branch", "release"]);
    let wt = create_worktree(repo.request("to-release")).unwrap();
    fs::write(wt.path.join("tracked"), "topic").unwrap();
    commit(&wt.path, "topic change");
    let before = git(&repo.root, &["worktree", "list", "--porcelain"]);
    let result = merge_worktree(&wt.path, "release", true).unwrap();
    assert_eq!(result.head_oid, git(&repo.root, &["rev-parse", "release"]));
    assert_eq!(
        git(&repo.root, &["worktree", "list", "--porcelain"]),
        before
    );
    assert_eq!(fs::read(repo.root.join("tracked")).unwrap(), b"base");
}

#[test]
fn removal_protects_dirty_untracked_and_unmerged_then_force_deletes() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("remove")).unwrap();
    fs::write(wt.path.join("tracked"), "changed").unwrap();
    assert!(matches!(
        remove_worktree(&wt.path, false, false),
        Err(WorktreeError::Dirty(_))
    ));
    git(&wt.path, &["restore", "tracked"]);
    fs::write(wt.path.join("untracked"), "new").unwrap();
    assert!(matches!(
        remove_worktree(&wt.path, false, false),
        Err(WorktreeError::Dirty(_))
    ));
    commit(&wt.path, "new unmerged");
    assert!(matches!(
        remove_worktree(&wt.path, false, false),
        Err(WorktreeError::Unmerged(_))
    ));
    fs::write(wt.path.join("other"), "more").unwrap();
    let result = remove_worktree(&wt.path, true, false).unwrap();
    assert!(result.removed && result.branch_deleted);
    assert!(!wt.path.exists());
    assert!(git(&repo.root, &["branch", "--list", &wt.branch]).is_empty());
    assert!(remove_worktree(&repo.root, true, false).is_err());
    assert!(repo.root.join("tracked").exists());
}

#[test]
fn removal_uses_recorded_base_and_respects_keep_branch() {
    let repo = Repo::new();
    git(&repo.root, &["branch", "other"]);
    let mut req = repo.request("keep");
    req.base_ref = Some("other".into());
    let wt = create_worktree(req).unwrap();
    fs::write(wt.path.join("tracked"), "private change").unwrap();
    commit(&wt.path, "new commit");
    merge_worktree(&wt.path, "main", true).unwrap();
    assert!(matches!(
        remove_worktree(&wt.path, false, false),
        Err(WorktreeError::Unmerged(_))
    ));
    merge_worktree(&wt.path, "other", true).unwrap();
    let result = remove_worktree(&wt.path, false, true).unwrap();
    assert!(result.removed && !result.branch_deleted);
    assert!(!wt.path.exists());
    assert_eq!(
        git(&repo.root, &["rev-parse", &wt.branch]),
        git(&repo.root, &["rev-parse", "main"])
    );
}

#[test]
fn gc_dry_run_preserves_entries_and_real_run_prunes_only_eligible_trees() {
    let repo = Repo::new();
    let root = &repo.root;
    let mut request = repo.request("clean");
    request.ttl_secs = Some(0);
    let clean = create_worktree(request).unwrap();
    let dirty = create_worktree(repo.request("dirty")).unwrap();
    fs::write(dirty.path.join("untracked"), "private").unwrap();
    let stale = create_worktree(repo.request("stale")).unwrap();
    fs::remove_dir_all(&stale.path).unwrap();
    let other = root.parent().unwrap().join("manual");
    git(
        root,
        &["worktree", "add", "-b", "manual", other.to_str().unwrap()],
    );
    let before = git(root, &["worktree", "list", "--porcelain"]);
    let preview = gc_worktrees(Some(root), true, None, false).unwrap();
    assert!(preview.dry_run && !preview.pruned && preview.removed.is_empty());
    assert_eq!(preview.would_remove, std::slice::from_ref(&clean.path));
    assert!(
        preview
            .skipped
            .iter()
            .any(|s| s.path == dirty.path && s.reason.contains("dirty"))
    );
    assert_eq!(git(root, &["worktree", "list", "--porcelain"]), before);
    assert!(clean.path.exists());
    let result = gc_worktrees(Some(root), false, None, false).unwrap();
    assert!(result.pruned);
    assert_eq!(result.removed, std::slice::from_ref(&clean.path));
    assert!(!clean.path.exists());
    assert!(git(root, &["branch", "--list", &clean.branch]).is_empty());
    assert!(
        !git(root, &["worktree", "list", "--porcelain"]).contains(stale.path.to_str().unwrap())
    );
    assert!(dirty.path.exists() && other.exists() && root.exists());
}

#[test]
fn gc_combines_recorded_ttl_request_override_and_merged_only() {
    let repo = Repo::new();
    let root = &repo.root;
    let mut req = repo.request("expired");
    req.path = Some(root.parent().unwrap().join("custom"));
    req.ttl_secs = Some(0);
    let expired = create_worktree(req).unwrap();
    fs::write(expired.path.join("unique"), "work").unwrap();
    commit(&expired.path, "unmerged work");
    let fresh = create_worktree(repo.request("fresh")).unwrap();
    let future = gc_worktrees(Some(root), true, Some(u64::MAX), true).unwrap();
    assert!(future.would_remove.is_empty());
    let merged = gc_worktrees(Some(root), true, Some(0), true).unwrap();
    assert_eq!(merged.would_remove, std::slice::from_ref(&fresh.path));
    let pending = gc_worktrees(Some(root), true, Some(u64::MAX), false).unwrap();
    assert!(pending.would_remove.is_empty());
    let result = gc_worktrees(Some(root), false, None, false).unwrap();
    assert_eq!(result.removed, vec![expired.path.clone()]);
    assert!(!expired.path.exists() && fresh.path.exists());
    assert_eq!(
        git(root, &["show", &format!("{}:unique", expired.branch)]),
        "work"
    );
}

#[test]
fn gc_never_forces_dirty_locked_or_switched_worktrees() {
    let repo = Repo::new();
    let root = &repo.root;
    let dirty = create_worktree(repo.request("dirty")).unwrap();
    fs::write(dirty.path.join("tracked"), "private").unwrap();
    let locked = create_worktree(repo.request("locked")).unwrap();
    git(root, &["worktree", "lock", locked.path.to_str().unwrap()]);
    let switched = create_worktree(repo.request("switched")).unwrap();
    git(&switched.path, &["checkout", "-b", "unrelated"]);
    let result = gc_worktrees(Some(root), false, Some(0), false).unwrap();
    assert!(result.removed.is_empty());
    assert_eq!(result.skipped.len(), 3);
    assert!(dirty.path.exists() && locked.path.exists() && switched.path.exists());
}

#[cfg(unix)]
#[test]
fn sparse_paths_escape_git_patterns_and_trailing_spaces() {
    let repo = Repo::new();
    let wanted = ["!注意", "#说明", "目录/文 件  ", r"目录/a\b", "目录/*?"];
    let others = ["注意", "说明", "目录/文 件", "目录/ab", "目录/a"];
    fs::create_dir(repo.root.join("目录")).unwrap();
    for rel in wanted.into_iter().chain(others) {
        fs::write(repo.root.join(rel), rel).unwrap();
    }
    commit(&repo.root, "literal paths");
    let mut req = repo.request("literal");
    req.sparse_paths = wanted.iter().map(|s| s.to_string()).collect();
    let wt = create_worktree(req).unwrap();
    for rel in wanted {
        assert_eq!(
            fs::read_to_string(wt.path.join(rel)).as_deref().ok(),
            Some(rel)
        );
    }
    for rel in others {
        assert!(!wt.path.join(rel).exists(), "{rel}");
    }
}

#[cfg(unix)]
#[test]
fn utf8_paths_links_and_aliases_survive_the_full_lifecycle() {
    use std::os::unix::fs::symlink;
    for invalid in ["..", "/", "\\", "\0", ".", ""] {
        assert!(validate_name(invalid).is_err());
    }
    let mut repo = Repo::new();
    let parent = repo.root.parent().unwrap().to_owned();
    let renamed = parent.join("主 仓库");
    fs::rename(&repo.root, &renamed).unwrap();
    repo.root = renamed;
    let file = "跟踪 文件.txt";
    let link = "相对 链接";
    fs::write(repo.root.join(file), "原文").unwrap();
    symlink(file, repo.root.join(link)).unwrap();
    commit(&repo.root, "中文和空格");
    let mut req = repo.request("utf8");
    req.path = Some(parent.join("工作 树"));
    let wt = create_worktree(req).unwrap();
    assert_eq!(fs::read_link(wt.path.join(link)).unwrap(), Path::new(file));
    let state = inspect_worktree(&wt.path, None).unwrap();
    assert!(state.exists && state.is_merged && !state.dirty);
    fs::write(wt.path.join(link), "修改").unwrap();
    assert_eq!(fs::read_to_string(repo.root.join(file)).unwrap(), "原文");
    commit(&wt.path, "修改文件");
    assert!(merge_worktree(&wt.path, "main", true).unwrap().merged);
    assert_eq!(fs::read_to_string(repo.root.join(link)).unwrap(), "修改");
    let alias = parent.join("软链 前缀");
    symlink(&parent, &alias).unwrap();
    assert!(remove_worktree(alias.join("主 仓库"), true, false).is_err());
    assert!(
        remove_worktree(alias.join("工作 树"), false, false)
            .unwrap()
            .branch_deleted
    );
    assert!(!wt.path.exists());
}

#[cfg(unix)]
#[test]
fn gc_recognizes_an_equivalent_prefix_but_rejects_different_paths() {
    let repo = Repo::new();
    let mut wt = create_worktree(repo.request("prefix")).unwrap();
    let parent = wt.path.parent().unwrap();
    let alias = repo.root.parent().unwrap().join("alias");
    std::os::unix::fs::symlink(parent, &alias).unwrap();
    let metadata = PathBuf::from(git(&wt.path, &["rev-parse", "--absolute-git-dir"]))
        .join("flock-worktree.json");
    wt.path = repo.root.clone();
    fs::write(&metadata, serde_json::to_vec(&wt).unwrap()).unwrap();
    assert!(
        gc_worktrees(Some(&repo.root), true, Some(0), false)
            .unwrap()
            .would_remove
            .is_empty()
    );
    wt.path = alias.join("prefix");
    fs::write(&metadata, serde_json::to_vec(&wt).unwrap()).unwrap();
    assert_eq!(
        gc_worktrees(Some(&repo.root), false, Some(0), false)
            .unwrap()
            .removed
            .len(),
        1
    );
    assert!(!wt.path.exists() && repo.root.exists());
}

#[test]
fn merge_conflict_on_inactive_target_cleans_up_scratch_checkout() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("conflicting")).unwrap();
    fs::write(wt.path.join("tracked"), "topic").unwrap();
    commit(&wt.path, "topic change");
    fs::write(repo.root.join("tracked"), "target").unwrap();
    commit(&repo.root, "target change");
    git(&repo.root, &["branch", "release"]);
    let before = git(&repo.root, &["worktree", "list", "--porcelain"]);
    assert!(merge_worktree(&wt.path, "release", false).is_err());
    assert_eq!(
        git(&repo.root, &["worktree", "list", "--porcelain"]),
        before
    );
    assert_eq!(
        git(&repo.root, &["rev-parse", "release"]),
        git(&repo.root, &["rev-parse", "HEAD"])
    );
}

#[test]
fn mutations_refuse_a_switched_checkout_even_with_force() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("original")).unwrap();
    git(&wt.path, &["switch", "-c", "manual-topic"]);
    fs::write(wt.path.join("new"), "other work").unwrap();
    commit(&wt.path, "different branch");
    assert!(merge_worktree(&wt.path, "main", true).is_err());
    assert!(!repo.root.join("new").exists());
    assert!(remove_worktree(&wt.path, true, false).is_err());
    assert!(wt.path.exists());
}

#[test]
fn pending_merge_is_not_a_clean_worktree() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("pending")).unwrap();
    git(&repo.root, &["commit", "--allow-empty", "-m", "empty"]);
    git(&wt.path, &["merge", "--no-commit", "--no-ff", "main"]);
    assert!(inspect_worktree(&wt.path, None).unwrap().dirty);
    assert!(remove_worktree(&wt.path, false, false).is_err());
    assert!(
        gc_worktrees(Some(&repo.root), true, Some(0), false)
            .unwrap()
            .would_remove
            .is_empty()
    );
}

#[test]
fn gc_respects_fresh_checkouts_and_preserves_expired_unmerged_branches() {
    let repo = Repo::new();
    let wt = create_worktree(repo.request("in-use")).unwrap();
    let collect = |ttl, dry_run| gc_worktrees(Some(&repo.root), dry_run, ttl, false).unwrap();
    assert!(collect(None, true).would_remove.is_empty());
    assert!(collect(Some(86400), true).would_remove.is_empty());
    fs::write(wt.path.join("extra"), "saved").unwrap();
    commit(&wt.path, "topic");
    assert_eq!(collect(Some(0), true).would_remove, vec![wt.path.clone()]);
    assert_eq!(collect(Some(0), false).removed, vec![wt.path]);
    assert_eq!(
        git(&repo.root, &["show", &format!("{}:extra", wt.branch)]),
        "saved"
    );
}

#[test]
fn revision_base_uses_explicit_merge_target_for_later_inspection() {
    let repo = Repo::new();
    let mut req = repo.request("revision");
    req.base_ref = Some("HEAD~0".into());
    let wt = create_worktree(req).unwrap();
    fs::write(wt.path.join("extra"), "new").unwrap();
    commit(&wt.path, "topic");
    merge_worktree(&wt.path, "main", true).unwrap();
    assert!(
        inspect_worktree(&wt.path, Some(wt.base_ref.as_str()))
            .unwrap()
            .is_merged
    );
    assert!(remove_worktree(&wt.path, false, false).is_ok());
}

#[test]
fn registered_inspection_leaves_the_index_untouched_and_respects_existing_locks() {
    use flock_worktree::git::{CheckoutGuard, inspect_registered_mode};

    let repo = Repo::new();
    let wt = create_worktree(repo.request("readonly")).unwrap();
    let guard = CheckoutGuard::registered(&wt, None);
    let inspect = || inspect_registered_mode(&wt.path, None, &guard, true).unwrap();
    let admin = PathBuf::from(git(&wt.path, &["rev-parse", "--absolute-git-dir"]));
    let index = admin.join("index");
    let before = fs::read(&index).unwrap();
    // Force a stat refresh without changing the tracked contents. Writing
    // the refreshed index would briefly expose index.lock to other readers.
    fs::File::options()
        .write(true)
        .open(wt.path.join("tracked"))
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
        .unwrap();
    let view = inspect();
    assert!(view.exists && !view.dirty);
    assert!(
        fs::read(index).unwrap() == before,
        "inspection rewrote the index"
    );

    fs::write(admin.join("index.lock"), []).unwrap();
    assert!(inspect().dirty);
    assert!(matches!(
        remove_worktree(&wt.path, false, false),
        Err(WorktreeError::Dirty(_))
    ));
}

#[test]
fn listing_uses_the_creation_snapshot_but_status_measures_live_disk_usage() {
    use flock_worktree::git::{CheckoutGuard, inspect_registered_mode};

    let repo = Repo::new();
    let wt = create_worktree(repo.request("summary")).unwrap();
    fs::create_dir(wt.path.join("target")).unwrap();
    fs::write(wt.path.join("target/large"), vec![42; 16384]).unwrap();
    let summary = flock_worktree::git::inspect_summary(&wt.path, &wt.base_ref).unwrap();
    assert_eq!(summary.disk, wt.disk);
    let status = inspect_worktree(&wt.path, None).unwrap();
    assert!(status.disk.logical_bytes >= wt.disk.logical_bytes + 16384);
    let guard = CheckoutGuard::registered(&wt, None);
    for (snapshot, expected) in [(true, summary), (false, status)] {
        let registered =
            inspect_registered_mode(&wt.path, Some(&wt.base_ref), &guard, snapshot).unwrap();
        assert_eq!(registered, expected);
    }
}

#[test]
fn gc_does_not_collect_a_different_repository_at_a_stale_path() {
    let first = Repo::new();
    let second = Repo::new();
    let old = create_worktree(first.request("shared")).unwrap();
    fs::remove_dir_all(&old.path).unwrap();
    let mut req = second.request("shared");
    req.path = Some(old.path.clone());
    let replacement = create_worktree(req).unwrap();
    for dry_run in [true, false] {
        let gc = gc_worktrees(Some(&first.root), dry_run, Some(0), false).unwrap();
        assert!(
            gc.would_remove.is_empty() && gc.removed.is_empty(),
            "{gc:?}"
        );
        assert!(replacement.path.exists());
    }
}

#[test]
fn managed_identity_must_match_even_if_the_path_branch_and_head_match() {
    use flock_worktree::git::{
        CheckoutGuard, MergeStrategy, create_managed, merge_checked, remove_checked,
    };
    let repo = Repo::new();
    let (wt, head) = create_managed(&repo.request("managed"), Some("current".into())).unwrap();
    let mut stale = CheckoutGuard::registered(&wt, Some(head));
    stale.expected_managed_id = Some("previous".into());
    assert!(matches!(
        merge_checked(&wt.path, None, MergeStrategy::FastForward, &stale),
        Err(WorktreeError::Changed(_))
    ));
    assert!(matches!(
        remove_checked(&wt.path, &stale, true, false),
        Err(WorktreeError::Changed(_))
    ));
    assert!(wt.path.exists());
}
