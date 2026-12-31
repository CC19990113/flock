use flock_worktree::{WorktreeArtifactMode as Mode, WorktreeConfig, validate_name};
use std::fs;

#[test]
fn defaults_workspace_discovery_and_overrides() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dirs = [
        "target",
        "node_modules",
        ".venv",
        "venv",
        ".next",
        ".nuxt",
        ".turbo",
        ".build",
        ".gradle",
        "dist",
        "apps/web/node_modules",
        "packages/ui/node_modules",
    ];
    for dir in dirs.into_iter().chain(["extra", "apps/a/b/node_modules"]) {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    let config = WorktreeConfig::load(root).unwrap();
    assert_eq!(config, WorktreeConfig::default());
    let found = config.discover(root).unwrap();
    assert_eq!(found.len(), dirs.len());
    for dir in dirs {
        assert_eq!(found[dir], Mode::Cow);
    }
    fs::write(
        root.join(".flock-worktree.toml"),
        r#"
base_ref = "release"
artifact_mode = "shared"
[artifacts]
target = "skip"
extra = "symlink"
"packages/ui/node_modules" = "cow"
"#,
    )
    .unwrap();
    let config = WorktreeConfig::load(root).unwrap();
    assert_eq!(config.base_ref.as_deref(), Some("release"));
    let found = config.discover(root).unwrap();
    assert_eq!(found["apps/web/node_modules"], Mode::Shared);
    assert_eq!(found["packages/ui/node_modules"], Mode::Cow);
    assert_eq!(found["extra"], Mode::Symlink);
    assert_eq!(found["target"], Mode::Skip);
    assert_eq!(
        serde_json::from_str::<WorktreeConfig>(&serde_json::to_string(&config).unwrap()).unwrap(),
        config
    );
}

#[test]
fn invalid_names_and_artifact_paths_are_rejected() {
    for name in ["", ".", "..", "../x", "a/b", "a\\b", "\0", "x y", "bad:"] {
        assert!(validate_name(name).is_err(), "{name:?}");
    }
    validate_name("task_1.2-beta").unwrap();
    let tmp = tempfile::tempdir().unwrap();
    for path in [
        "../escape",
        "/absolute",
        "x/../outside",
        ".git",
        "a/.GiT/config",
        ".",
    ] {
        fs::write(
            tmp.path().join(".flock-worktree.toml"),
            format!("[artifacts]\n'{path}' = 'cow'\n"),
        )
        .unwrap();
        assert!(WorktreeConfig::load(tmp.path()).is_err(), "{path:?}");
    }
}

#[test]
fn json_contract_matches_core() {
    use flock_worktree::{
        WorktreeArtifactRecord, WorktreeCowBackend as Backend, WorktreeDiskUsage,
    };
    use serde_json::{json, to_value};
    assert_eq!(
        to_value([
            Backend::ApfsClonefile,
            Backend::LinuxReflink,
            Backend::WindowsBlockClone,
            Backend::FallbackCopy
        ])
        .unwrap(),
        json!([
            "apfs_clonefile",
            "linux_reflink",
            "windows_block_clone",
            "fallback_copy"
        ])
    );
    assert_eq!(
        to_value([Mode::Cow, Mode::Symlink, Mode::Shared, Mode::Skip]).unwrap(),
        json!(["cow", "symlink", "shared", "skip"])
    );
    let record = WorktreeArtifactRecord {
        rel_path: "target".into(),
        mode: Mode::Cow,
        logical_bytes: 24,
        physical_bytes: 16,
    };
    assert_eq!(
        to_value(record).unwrap(),
        json!({"rel_path":"target","mode":"cow","logical_bytes":24,"physical_bytes":16})
    );
    let disk = WorktreeDiskUsage {
        logical_bytes: 24,
        physical_bytes: 16,
        estimated_saved_bytes: 8,
    };
    assert_eq!(
        to_value(disk).unwrap(),
        json!({"logical_bytes":24,"physical_bytes":16,"estimated_saved_bytes":8})
    );
}
