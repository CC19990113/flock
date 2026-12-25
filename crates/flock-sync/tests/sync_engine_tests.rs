use flock_core::{ManifestEntryKind, WorkspaceManifest};
use flock_sync::{
    apply_plan, attach_tombstones, diff_manifests, init_sandbox_git_baseline,
    materialize_manifest_to_dir, pack_tar_zst, plan_apply, remove_sandbox_dir,
    resolve_sandbox_path, rollback_backup, scan_workspace, unpack_tar_zst_verified, BlobStore,
    ScanLimits,
};
use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

#[test]
fn scan_enforces_gitignore_hard_deny_and_secret_redaction() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(".gitignore"), "ignored.log\n!.env\n").unwrap();
    fs::write(root.join("ignored.log"), "skip me").unwrap();
    fs::write(root.join(".env"), "SECRET=abc").unwrap();
    fs::write(root.join(".env.example"), "SECRET=").unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/config"), "[core]\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/app.rs"),
        concat!(
            "fn main() { let _k = \"",
            "sk",
            "-",
            "abcdefghijklmnopqrstuvwxyz1234\"; }\n"
        ),
    )
    .unwrap();

    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink("/etc/hosts", root.join("link_hosts"));
    }

    let out = scan_workspace(root, "proj-1", None, &ScanLimits::default()).unwrap();
    let paths: Vec<&str> = out.manifest.entries.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"src/app.rs"));
    assert!(paths.contains(&".env.example"));
    assert!(!paths.contains(&"ignored.log"));
    assert!(!paths.contains(&".env")); // hard deny beats !.env negation
    assert!(!paths.contains(&".git/config"));
    assert!(!paths.contains(&"link_hosts"));
    assert!(out.denied_count >= 1);
    assert_eq!(out.secret_findings.len(), 1);
    assert_eq!(out.secret_findings[0].rule, "api_secret_key");
}

#[test]
fn tar_zst_roundtrip_and_rejects_symlink_entries() {
    let src = tempfile::tempdir().unwrap();
    fs::create_dir_all(src.path().join("src")).unwrap();
    fs::write(src.path().join("src/lib.rs"), "pub fn hi() -> u32 { 42 }\n").unwrap();
    fs::write(src.path().join("README.md"), "# demo\n").unwrap();

    let scan = scan_workspace(src.path(), "proj-tar", None, &ScanLimits::default()).unwrap();
    let archive = pack_tar_zst(src.path(), &scan.manifest).unwrap();

    let blobs_dir = tempfile::tempdir().unwrap();
    let store = BlobStore::new(blobs_dir.path().to_path_buf());
    store.ensure_root().unwrap();

    let unpacked = unpack_tar_zst_verified(
        &archive,
        &scan.manifest,
        &store,
        10 * 1024 * 1024,
        50 * 1024 * 1024,
    )
    .unwrap();
    assert!(unpacked > 0);

    let sb_root = tempfile::tempdir().unwrap();
    let sb = resolve_sandbox_path(sb_root.path(), "node-a", "proj-tar").unwrap();
    let staging = sb_root.path().join(".staging");
    materialize_manifest_to_dir(&scan.manifest, &store, &sb, &staging).unwrap();
    assert_eq!(
        fs::read_to_string(sb.join("src/lib.rs")).unwrap(),
        "pub fn hi() -> u32 { 42 }\n"
    );

    // Build a malicious tar.zst containing a symlink entry and verify rejection.
    let mut enc = zstd::stream::Encoder::new(Vec::new(), 1).unwrap();
    {
        let mut builder = tar::Builder::new(&mut enc);
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Symlink);
        hdr.set_size(0);
        hdr.set_cksum();
        builder
            .append_link(&mut hdr, "evil", "/etc/passwd")
            .unwrap();
        builder.finish().unwrap();
    }
    let bad_archive = enc.finish().unwrap();
    let err = unpack_tar_zst_verified(
        &bad_archive,
        &scan.manifest,
        &store,
        10 * 1024 * 1024,
        50 * 1024 * 1024,
    );
    assert!(err.is_err());

    // Synthetic git baseline uses empty hooksPath.
    init_sandbox_git_baseline(&sb, &scan.manifest.revision).unwrap();
    assert!(sb.join(".git").is_dir());
    let hooks = Command::new("git")
        .current_dir(&sb)
        .args(["config", "core.hooksPath"])
        .output()
        .unwrap();
    let hooks_str = String::from_utf8_lossy(&hooks.stdout);
    assert!(hooks_str.trim() == "/dev/null" || hooks_str.trim() == "NUL");

    assert!(remove_sandbox_dir(sb_root.path(), &sb).unwrap());
    assert!(!sb.exists());
}

#[test]
fn diff_detects_zero_copy_rename_and_tombstones() {
    let base_dir = tempfile::tempdir().unwrap();
    fs::write(base_dir.path().join("old.txt"), "hello world").unwrap();
    fs::write(base_dir.path().join("drop.txt"), "remove me").unwrap();

    let base_scan = scan_workspace(base_dir.path(), "proj-ren", None, &ScanLimits::default()).unwrap();
    let mut known_blobs = BTreeSet::new();
    for e in &base_scan.manifest.entries {
        if let Some(h) = &e.blake3 {
            known_blobs.insert(h.clone());
        }
    }

    let next_dir = tempfile::tempdir().unwrap();
    fs::write(next_dir.path().join("new.txt"), "hello world").unwrap();
    let mut next_scan = scan_workspace(
        next_dir.path(),
        "proj-ren",
        Some(&base_scan.manifest.revision),
        &ScanLimits::default(),
    )
    .unwrap();
    attach_tombstones(&base_scan.manifest, &mut next_scan.manifest);

    let diff = diff_manifests(Some(&base_scan.manifest), &next_scan.manifest, &known_blobs);
    assert_eq!(diff.renamed_zero_copy, vec!["new.txt"]);
    assert!(diff.missing_blobs.is_empty());
    assert!(diff.deleted.contains(&"old.txt".to_string()));
    assert!(diff.deleted.contains(&"drop.txt".to_string()));
    assert!(next_scan
        .manifest
        .entries
        .iter()
        .any(|e| e.path == "drop.txt" && e.kind == ManifestEntryKind::Tombstone));
}

#[test]
fn apply_plan_stops_whole_batch_on_mixed_conflict_and_rolls_back_clean_apply() {
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let blobs_dir = tempfile::tempdir().unwrap();
    let backups_dir = tempfile::tempdir().unwrap();
    let store = BlobStore::new(blobs_dir.path().to_path_buf());
    store.ensure_root().unwrap();

    fs::write(local.path().join("a.txt"), "base a\n").unwrap();
    fs::write(local.path().join("b.txt"), "base b\n").unwrap();
    fs::write(remote.path().join("a.txt"), "remote a\n").unwrap();
    fs::write(remote.path().join("b.txt"), "remote b\n").unwrap();
    fs::write(remote.path().join("c.txt"), "new c\n").unwrap();

    let base: WorkspaceManifest = scan_workspace(local.path(), "p-apply", None, &ScanLimits::default())
        .unwrap()
        .manifest;
    let mut cand = scan_workspace(
        remote.path(),
        "p-apply",
        Some(&base.revision),
        &ScanLimits::default(),
    )
    .unwrap()
    .manifest;
    attach_tombstones(&base, &mut cand);
    for e in &cand.entries {
        if e.kind == ManifestEntryKind::Regular {
            store.ingest_file(&remote.path().join(&e.path)).unwrap();
        }
    }

    // 1. Introduce local conflict on b.txt -> entire batch must halt before touching a.txt or c.txt!
    fs::write(local.path().join("b.txt"), "local conflict b\n").unwrap();
    let plan_conflict = plan_apply(&base, &cand, local.path(), &store).unwrap();
    let res_conflict = apply_plan(
        "p-apply",
        &cand.revision,
        plan_conflict,
        local.path(),
        &store,
        backups_dir.path(),
    )
    .unwrap();
    assert!(!res_conflict.applied);
    assert_eq!(res_conflict.conflicts.len(), 1);
    assert_eq!(res_conflict.conflicts[0].path, "b.txt");
    assert_eq!(fs::read_to_string(local.path().join("a.txt")).unwrap(), "base a\n");
    assert!(!local.path().join("c.txt").exists());

    // 2. Restore b.txt -> conflict-free auto-apply succeeds with backup, and rollback restores pre-image.
    fs::write(local.path().join("b.txt"), "base b\n").unwrap();
    let plan_ok = plan_apply(&base, &cand, local.path(), &store).unwrap();
    let res_ok = apply_plan(
        "p-apply",
        &cand.revision,
        plan_ok,
        local.path(),
        &store,
        backups_dir.path(),
    )
    .unwrap();
    assert!(res_ok.applied);
    assert_eq!(res_ok.written_files, 3);
    assert_eq!(fs::read_to_string(local.path().join("a.txt")).unwrap(), "remote a\n");
    assert_eq!(fs::read_to_string(local.path().join("c.txt")).unwrap(), "new c\n");

    let bk_dir = std::path::PathBuf::from(res_ok.backup_dir.unwrap());
    let restored = rollback_backup(&bk_dir, local.path()).unwrap();
    assert_eq!(restored, 3);
    assert_eq!(fs::read_to_string(local.path().join("a.txt")).unwrap(), "base a\n");
    assert!(!local.path().join("c.txt").exists());
}

#[test]
fn validate_manifest_rejects_forged_revision_and_forged_size_totals() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ok.txt"), "hello world").unwrap();
    let base = scan_workspace(dir.path(), "proj-sec", None, &ScanLimits::default())
        .unwrap()
        .manifest;
    assert!(flock_sync::validate_manifest(&base, 1024, 4096, 100).is_ok());

    let mut bad_rev = base.clone();
    bad_rev.revision = "/tmp/evil".into();
    assert!(flock_sync::validate_manifest(&bad_rev, 1024, 4096, 100).is_err());

    let mut bad_bytes = base.clone();
    bad_bytes.total_bytes = 0;
    assert!(flock_sync::validate_manifest(&bad_bytes, 1024, 4096, 100).is_err());

    let mut bad_files = base;
    bad_files.total_files = 999;
    assert!(flock_sync::validate_manifest(&bad_files, 1024, 4096, 100).is_err());
}

#[test]
fn non_git_workspace_still_honors_gitignore() {
    let dir = tempfile::tempdir().unwrap();
    // Intentionally NO `.git` directory!
    fs::write(dir.path().join(".gitignore"), "ignored.log\n").unwrap();
    fs::write(dir.path().join("ignored.log"), "must skip").unwrap();
    fs::write(dir.path().join("keep.txt"), "keep me").unwrap();

    let scan = scan_workspace(dir.path(), "proj-nogit", None, &ScanLimits::default()).unwrap();
    let paths: Vec<&str> = scan.manifest.entries.iter().map(|e| e.path.as_str()).collect();
    assert!(paths.contains(&"keep.txt"));
    assert!(!paths.contains(&"ignored.log"));
}
