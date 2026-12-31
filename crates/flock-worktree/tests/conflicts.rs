use flock_worktree::conflicts::*;
use std::{fs, path::Path, process::Command};

const BASE: &str = "first\nsecond\nthird\nlast\n";
const LEFT: &str = "left\nsecond\nthird\nlast\n";
const RIGHT: &str = "first\nsecond\nthird\nright\n";

fn git(at: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .current_dir(at)
        .args([
            "-c",
            "user.name=Worktree Test",
            "-c",
            "user.email=test@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "fixture git {} failed", args[0]);
    String::from_utf8(out.stdout)
        .unwrap()
        .trim_end()
        .to_string()
}

fn commit(at: &Path) {
    git(at, &["add", "-A"]);
    git(at, &["commit", "-qm", "fixture"]);
}

struct Pair {
    dir: tempfile::TempDir,
    left: ConflictWorktree,
    right: ConflictWorktree,
    base: String,
}

impl Pair {
    fn new() -> Self {
        let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let root = dir.path().join("repo");
        fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "--template=", "-b", "main"]);
        fs::write(root.join("shared"), BASE).unwrap();
        commit(&root);
        let base = git(&root, &["rev-parse", "HEAD"]);
        let checkout = |name: &str| {
            let path = dir.path().join(name);
            git(
                &root,
                &["worktree", "add", "-qb", name, path.to_str().unwrap()],
            );
            ConflictWorktree {
                worktree_id: format!("id-{name}"),
                room_id: Some(format!("room-{name}")),
                branch: name.into(),
                path,
            }
        };
        let left = checkout("left");
        let right = checkout("right");
        Self {
            dir,
            left,
            right,
            base,
        }
    }

    fn scan(&self) -> ConflictReport {
        analyze_conflicts(&self.left, &self.right, ConflictLimits::default())
    }
}

#[test]
fn committed_disjoint_hunks_use_actual_merge_base_and_stable_ids() {
    let pair = Pair::new();
    for (side, data) in [(&pair.left, LEFT), (&pair.right, RIGHT)] {
        fs::write(side.path.join("shared"), data).unwrap();
        commit(&side.path);
    }
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.merge_base.as_ref(), Some(&pair.base));
    assert_eq!(report.left.worktree_id, "id-left");
    assert_eq!(report.left.branch, "left");
    assert_eq!(report.right.room_id.as_deref(), Some("room-right"));
    assert_eq!(report.right.branch, "right");
    assert_eq!(report.files.len(), 1);
    let file = &report.files[0];
    assert_eq!(file.path, "shared");
    assert!(file.left.committed && file.right.committed);
    assert_eq!(file.risk, ConflictRisk::Overlap);
    assert_eq!(file.evidence, Evidence::CleanMerge);
}

#[test]
fn committed_same_hunk_is_confirmed() {
    let pair = Pair::new();
    for (side, data) in [
        (&pair.left, LEFT),
        (&pair.right, "other\nsecond\nthird\nlast\n"),
    ] {
        fs::write(side.path.join("shared"), data).unwrap();
        commit(&side.path);
    }
    let report = pair.scan();
    assert_eq!(report.files[0].risk, ConflictRisk::Confirmed);
    assert_eq!(report.files[0].evidence, Evidence::ContentConflict);
}

#[test]
fn staged_change_compares_against_other_commit() {
    let pair = Pair::new();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    git(&pair.left.path, &["add", "shared"]);
    fs::write(pair.right.path.join("shared"), RIGHT).unwrap();
    commit(&pair.right.path);
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files.len(), 1);
    let file = &report.files[0];
    assert_eq!(file.risk, ConflictRisk::Overlap);
    assert!(!file.left.committed && file.right.committed);
    assert!(file.left.staged && !file.right.staged);
}

#[test]
fn working_copy_overrides_index_and_reverting_clears_risk() {
    let pair = Pair::new();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    fs::write(pair.right.path.join("shared"), RIGHT).unwrap();
    git(&pair.right.path, &["add", "shared"]);
    fs::write(
        pair.right.path.join("shared"),
        "other\nsecond\nthird\nlast\n",
    )
    .unwrap();
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files.len(), 1);
    let file = &report.files[0];
    assert_eq!(file.risk, ConflictRisk::Confirmed);
    assert!(!file.left.staged && file.right.staged);
    assert!(file.left.unstaged && file.right.unstaged);

    fs::write(pair.left.path.join("shared"), BASE).unwrap();
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert!(report.files.is_empty());
}

#[test]
fn modify_delete_detects_unstaged_staged_and_committed_deletions() {
    let pair = Pair::new();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    fs::remove_file(pair.right.path.join("shared")).unwrap();
    for layer in ["unstaged", "staged", "committed"] {
        match layer {
            "staged" => {
                git(&pair.right.path, &["add", "-u"]);
            }
            "committed" => commit(&pair.right.path),
            _ => {}
        }
        let report = pair.scan();
        assert_eq!(report.incomplete, None, "{layer}");
        assert_eq!(report.files.len(), 1, "{layer}");
        let file = &report.files[0];
        assert_eq!(file.risk, ConflictRisk::Confirmed);
        assert_eq!(file.evidence, Evidence::ModifyDelete);
        assert!(file.right.deleted && !file.left.deleted);
        assert_eq!(file.right.unstaged, layer == "unstaged");
        assert_eq!(file.right.staged, layer == "staged");
        assert_eq!(file.right.committed, layer == "committed");
    }
}

#[test]
fn untracked_add_add_preserves_special_names_and_ignores_excluded_files() {
    let pair = Pair::new();
    #[cfg(unix)]
    let name = "-引号 \"\t\n[ab]\\x";
    #[cfg(not(unix))]
    let name = "-空 格[ab]";
    for (side, data) in [(&pair.left, LEFT), (&pair.right, RIGHT)] {
        fs::write(side.path.join(name), data).unwrap();
        fs::write(side.path.join("same"), BASE).unwrap();
        fs::write(side.path.join(".gitignore"), "ignored\n").unwrap();
        fs::write(side.path.join("ignored"), data).unwrap();
    }
    fs::write(pair.left.path.join("left-only"), LEFT).unwrap();
    git(&pair.right.path, &["add", "--", "same"]);
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files.len(), 3);
    let added = report.files.iter().find(|file| file.path == name).unwrap();
    assert_eq!(added.risk, ConflictRisk::Confirmed);
    assert_eq!(added.evidence, Evidence::AddAdd);
    assert!(added.left.untracked && added.right.untracked);
    let same = report
        .files
        .iter()
        .find(|file| file.path == "same")
        .unwrap();
    assert!(same.left.untracked && same.right.staged);
    assert_eq!(same.risk, ConflictRisk::Overlap);
}

#[test]
fn bounded_analysis_distinguishes_unknown_from_clean_and_conflict() {
    use std::time::Duration;
    let pair = Pair::new();
    for (side, byte) in [(&pair.left, b'L'), (&pair.right, b'R')] {
        fs::write(side.path.join("binary"), [0, 1]).unwrap();
        fs::write(side.path.join("large"), [byte; 129]).unwrap();
    }
    let limits = ConflictLimits {
        max_file_bytes: 128,
        ..Default::default()
    };
    let scan = |limits| analyze_conflicts(&pair.left, &pair.right, limits);
    let report = scan(limits);
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files.len(), 2);
    assert!(report.files.iter().all(|f| f.risk == ConflictRisk::Unknown));
    assert_eq!(
        report.files[0].evidence,
        Evidence::Unknown(UnknownReason::Binary)
    );
    assert_eq!(
        report.files[1].evidence,
        Evidence::Unknown(UnknownReason::TooLarge)
    );

    let limited = scan(ConflictLimits {
        max_files: 1,
        ..limits
    });
    assert_eq!(limited.files.len(), 1);
    assert_eq!(limited.incomplete, Some(UnknownReason::FileLimit));
    let timeout = scan(ConflictLimits {
        timeout: Duration::ZERO,
        ..limits
    });
    assert_eq!(timeout.incomplete, Some(UnknownReason::Timeout));
    assert!(timeout.files.is_empty());
}

#[test]
fn unrelated_or_mismatched_checkouts_never_report_clean() {
    let mut pair = Pair::new();
    let other = Pair::new();
    let report = analyze_conflicts(&pair.left, &other.right, ConflictLimits::default());
    assert_eq!(report.incomplete, Some(UnknownReason::InvalidCheckout));
    git(&pair.right.path, &["switch", "--orphan", "independent"]);
    fs::write(pair.right.path.join("shared"), RIGHT).unwrap();
    commit(&pair.right.path);
    assert_eq!(pair.scan().incomplete, Some(UnknownReason::InvalidCheckout));
    pair.right.branch = "independent".into();
    let report = pair.scan();
    assert_eq!(report.incomplete, Some(UnknownReason::NoUniqueBase));
    assert!(report.merge_base.is_none());
    assert!(report.files.is_empty());
}

#[test]
fn custom_attributes_are_unknown_without_invoking_drivers() {
    let pair = Pair::new();
    fs::write(
        pair.left.path.join(".gitattributes"),
        "shared merge=project\n",
    )
    .unwrap();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    fs::write(pair.right.path.join("shared"), RIGHT).unwrap();
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files[0].risk, ConflictRisk::Unknown);
    assert_eq!(
        report.files[0].evidence,
        Evidence::Unknown(UnknownReason::Unsupported)
    );
}

fn fixture_state(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, (u64, std::time::SystemTime)> {
    let mut entries = std::collections::BTreeMap::new();
    let mut todo = vec![root.to_owned()];
    while let Some(current) = todo.pop() {
        for entry in fs::read_dir(current).unwrap() {
            let path = entry.unwrap().path();
            let metadata = path.symlink_metadata().unwrap();
            entries.insert(path.clone(), (metadata.len(), metadata.modified().unwrap()));
            if metadata.is_dir() {
                todo.push(path);
            }
        }
    }
    entries
}

#[test]
fn read_only_scan_preserves_objects_refs_indices_and_working_files() {
    let pair = Pair::new();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    git(&pair.left.path, &["add", "shared"]);
    fs::write(pair.right.path.join("shared"), RIGHT).unwrap();
    let before = fixture_state(pair.dir.path());
    let report = pair.scan();
    let after = fixture_state(pair.dir.path());
    assert!(before == after, "source repository metadata changed");
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files[0].risk, ConflictRisk::Overlap);
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"risk\":\"overlap\""));
    assert!(!json.contains("second") && !json.contains(pair.dir.path().to_str().unwrap()));
    assert_eq!(
        serde_json::from_str::<ConflictReport>(&json).unwrap(),
        report
    );
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_not_merged_as_regular_text() {
    let pair = Pair::new();
    for (side, target) in [(&pair.left, "one"), (&pair.right, "two")] {
        std::os::unix::fs::symlink(target, side.path.join("link")).unwrap();
        commit(&side.path);
    }
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files[0].risk, ConflictRisk::Unknown);
    assert_eq!(
        report.files[0].evidence,
        Evidence::Unknown(UnknownReason::Unsupported)
    );
}

#[test]
fn renamed_file_does_not_claim_confirmed_modify_delete() {
    let pair = Pair::new();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    fs::rename(
        pair.right.path.join("shared"),
        pair.right.path.join("moved"),
    )
    .unwrap();
    commit(&pair.right.path);
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files.len(), 1);
    assert_eq!(report.files[0].risk, ConflictRisk::Unknown);
    assert_eq!(
        report.files[0].evidence,
        Evidence::Unknown(UnknownReason::PossibleRename)
    );
}

#[cfg(unix)]
#[test]
fn unstaged_executable_bit_change_is_not_silently_cleared() {
    use std::os::unix::fs::PermissionsExt;
    let pair = Pair::new();
    fs::write(pair.left.path.join("shared"), LEFT).unwrap();
    fs::set_permissions(
        pair.right.path.join("shared"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files.len(), 1);
    assert_eq!(report.files[0].risk, ConflictRisk::Unknown);
}

#[test]
fn detached_worktree_cannot_be_attributed_to_previous_branch() {
    let pair = Pair::new();
    git(&pair.right.path, &["switch", "--detach"]);
    let report = pair.scan();
    assert_eq!(report.incomplete, Some(UnknownReason::InvalidCheckout));
    assert!(report.files.is_empty());
}

#[test]
fn converted_line_endings_cannot_confirm_a_raw_text_conflict() {
    let pair = Pair::new();
    fs::write(
        pair.left.path.join(".gitattributes"),
        "shared text eol=crlf\n",
    )
    .unwrap();
    fs::write(pair.left.path.join("shared"), LEFT.replace('\n', "\r\n")).unwrap();
    fs::write(pair.right.path.join("shared"), RIGHT).unwrap();
    let report = pair.scan();
    assert_eq!(report.incomplete, None);
    assert_eq!(report.files[0].risk, ConflictRisk::Unknown);
}
