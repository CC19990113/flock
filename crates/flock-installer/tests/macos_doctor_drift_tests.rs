use flock_installer::{
    HarnessTarget::{self, Antigravity, DshDesktop},
    InstallerPaths, apply_with_paths, rollback_with_paths,
    stash::load_stash,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;

struct Sandbox {
    root: TempDir,
    paths: InstallerPaths,
}

impl Sandbox {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let base = root.path().join("测试 home");
        let paths = InstallerPaths::for_sandbox(
            base.join("home"),
            base.join("flock"),
            base.join("dsh"),
            base.join("gemini"),
            base.join("repo"),
        );
        fs::create_dir_all(&paths.flock_home).unwrap();
        fs::create_dir_all(paths.dsh_profile_dir()).unwrap();
        let src = paths.antigravity_adapter_src().unwrap();
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("plugin.json"), br#"{"name":"flock"}"#).unwrap();
        Self { root, paths }
    }

    fn apply(&self, target: HarnessTarget) -> bool {
        apply_with_paths(&self.paths, target, false)
            .unwrap()
            .changed
    }

    fn rollback(&self, target: HarnessTarget) -> bool {
        rollback_with_paths(&self.paths, target, false)
            .unwrap()
            .changed
    }
}

#[test]
fn antigravity_restores_original_exactly_once_across_upgrades() {
    let sb = Sandbox::new();
    let dest = sb.paths.antigravity_plugin_dest();
    fs::create_dir_all(dest.join("empty")).unwrap();
    fs::write(dest.join("original"), b"user").unwrap();
    fs::write(dest.join(".DS_Store"), b"keep").unwrap();
    assert!(sb.apply(Antigravity));
    let first = load_stash(&sb.paths)
        .unwrap()
        .antigravity
        .unwrap()
        .backup_dir
        .unwrap();
    assert!(!sb.apply(Antigravity));
    fs::write(
        sb.paths.antigravity_adapter_src().unwrap().join("upgrade"),
        b"new",
    )
    .unwrap();
    assert!(sb.apply(Antigravity));
    assert_eq!(
        load_stash(&sb.paths)
            .unwrap()
            .antigravity
            .unwrap()
            .backup_dir,
        Some(first)
    );
    assert!(sb.rollback(Antigravity));
    assert_eq!(fs::read(dest.join("original")).unwrap(), b"user");
    assert_eq!(fs::read(dest.join(".DS_Store")).unwrap(), b"keep");
    assert!(dest.join("empty").is_dir());
    assert!(!sb.rollback(Antigravity));
    assert!(!dest.join("plugin.json").exists());
    assert!(dest.join("original").exists());
}

#[test]
fn fresh_install_does_not_promote_upgrade_backup_or_remove_an_unowned_directory() {
    let sb = Sandbox::new();
    let dest = sb.paths.antigravity_plugin_dest();
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("keep"), b"original").unwrap();
    assert!(!sb.rollback(Antigravity));
    assert!(dest.join("keep").exists());
    let fresh = Sandbox::new();
    assert!(fresh.apply(Antigravity));
    fs::write(
        fresh.paths.antigravity_adapter_src().unwrap().join("new"),
        b"update",
    )
    .unwrap();
    assert!(fresh.apply(Antigravity));
    assert!(
        load_stash(&fresh.paths)
            .unwrap()
            .antigravity
            .unwrap()
            .backup_dir
            .is_none()
    );
    assert!(fresh.rollback(Antigravity));
    assert!(!fresh.paths.antigravity_plugin_dest().exists());
}

#[test]
fn missing_original_backup_keeps_installation_and_stash() {
    let sb = Sandbox::new();
    let dest = sb.paths.antigravity_plugin_dest();
    fs::create_dir_all(&dest).unwrap();
    assert!(sb.apply(Antigravity));
    let before = load_stash(&sb.paths).unwrap();
    fs::remove_dir(
        before
            .antigravity
            .as_ref()
            .unwrap()
            .backup_dir
            .as_ref()
            .unwrap(),
    )
    .unwrap();
    assert!(rollback_with_paths(&sb.paths, Antigravity, false).is_err());
    assert!(dest.join("plugin.json").is_file());
    assert_eq!(load_stash(&sb.paths).unwrap(), before);
}

fn dsh_source(root: &Path) -> PathBuf {
    let src = root.join("adapters/dsh-plugin-flock");
    fs::create_dir_all(src.join("lib")).unwrap();
    fs::write(
        src.join("package.json"),
        br#"{"name":"dsh-plugin-flock","version":"1"}"#,
    )
    .unwrap();
    fs::write(src.join("lib/host.js"), b"// built").unwrap();
    src
}

fn link(target: &Path, slot: &Path) {
    fs::create_dir_all(slot.parent().unwrap()).unwrap();
    flock_core::fs_util::create_dir_link(target, slot).unwrap();
}

#[test]
fn dsh_stash_and_fence_errors_precede_mutation() {
    let sb = Sandbox::new();
    let p = &sb.paths;
    dsh_source(p.repo_root.as_ref().unwrap());
    fs::write(p.stash_path(), b"{broken").unwrap();
    assert!(apply_with_paths(p, DshDesktop, false).is_err());
    assert!(fs::symlink_metadata(p.dsh_node_modules_link()).is_err());
    assert!(!p.dsh_cordis_patch_path().exists());
    fs::remove_file(p.stash_path()).unwrap();
    assert!(sb.apply(DshDesktop));
    let before = load_stash(p).unwrap();
    for marker in [
        flock_installer::FLOCK_BLOCK_START,
        flock_installer::FLOCK_BLOCK_END,
    ] {
        fs::write(p.dsh_cordis_patch_path(), marker).unwrap();
        assert!(rollback_with_paths(p, DshDesktop, false).is_err());
        assert!(p.dsh_node_modules_link().exists());
        assert_eq!(load_stash(p).unwrap(), before);
    }
}

#[test]
fn dsh_preserves_prior_link_on_reapply_and_second_rollback() {
    let mut sb = Sandbox::new();
    let slot = sb.paths.dsh_node_modules_link();
    let old = dsh_source(&sb.root.path().join("old"));
    link(&old, &slot);
    assert!(!sb.rollback(DshDesktop));
    dsh_source(sb.paths.repo_root.as_ref().unwrap());
    let yaml = sb.paths.dsh_cordis_patch_path();
    fs::write(&yaml, b"# user").unwrap();
    assert!(sb.apply(DshDesktop));
    let backup = load_stash(&sb.paths)
        .unwrap()
        .dsh_desktop
        .unwrap()
        .backup_dir;
    assert!(!sb.apply(DshDesktop));
    sb.paths.repo_root = Some(sb.root.path().join("new"));
    dsh_source(sb.paths.repo_root.as_ref().unwrap());
    assert!(sb.apply(DshDesktop));
    assert_eq!(
        load_stash(&sb.paths)
            .unwrap()
            .dsh_desktop
            .unwrap()
            .backup_dir,
        backup
    );
    assert!(sb.rollback(DshDesktop));
    assert!(!sb.rollback(DshDesktop));
    assert_eq!(slot.canonicalize().unwrap(), old.canonicalize().unwrap());
    assert_eq!(fs::read(yaml).unwrap(), b"# user");
}

#[test]
fn retargeted_link_survives_rollback() {
    let sb = Sandbox::new();
    let slot = sb.paths.dsh_node_modules_link();
    dsh_source(sb.paths.repo_root.as_ref().unwrap());
    assert!(sb.apply(DshDesktop));
    flock_core::fs_util::remove_dir_link(&slot).unwrap();
    let other = dsh_source(&sb.root.path().join("other"));
    link(&other, &slot);
    assert!(rollback_with_paths(&sb.paths, DshDesktop, false).is_err());
    assert_eq!(slot.canonicalize().unwrap(), other.canonicalize().unwrap());
    assert!(load_stash(&sb.paths).unwrap().dsh_desktop.is_some());
}

#[cfg(unix)]
#[test]
fn cordis_link_is_rejected_in_both_directions() {
    let sb = Sandbox::new();
    dsh_source(sb.paths.repo_root.as_ref().unwrap());
    assert!(sb.apply(DshDesktop));
    let path = sb.paths.dsh_cordis_patch_path();
    let other = sb.root.path().join("real");
    fs::rename(&path, &other).unwrap();
    std::os::unix::fs::symlink(&other, &path).unwrap();
    assert!(apply_with_paths(&sb.paths, DshDesktop, false).is_err());
    assert!(rollback_with_paths(&sb.paths, DshDesktop, false).is_err());
    assert!(path.is_symlink());
    assert!(sb.paths.dsh_node_modules_link().exists());
}

fn check(p: &InstallerPaths, name: &str) -> flock_installer::DoctorCheck {
    flock_installer::doctor_with_paths(p)
        .unwrap()
        .checks
        .into_iter()
        .find(|c| c.name == name)
        .unwrap()
}

#[test]
fn dsh_doctor_distinguishes_aliases_from_wrong_or_incomplete_targets() {
    let sb = Sandbox::new();
    let mut p = sb.paths.clone();
    let slot = p.dsh_node_modules_link();
    let root = p.repo_root.clone().unwrap();
    let src = dsh_source(&root);
    let bundle = sb.root.path().join("Flock.app/Contents/Resources");
    let other = dsh_source(&bundle);
    link(&other, &slot);
    assert!(!check(&p, "dsh_symlink").ok);
    p.repo_root = Some(bundle.clone());
    assert!(check(&p, "dsh_symlink").ok);
    flock_core::fs_util::remove_dir_link(&slot).unwrap();
    let alias = sb.root.path().join("alias");
    link(&root, &alias);
    p.repo_root = Some(alias);
    link(&src.join(""), &slot);
    assert!(check(&p, "dsh_symlink").ok);
    for file in ["package.json", "lib/host.js"] {
        fs::remove_file(src.join(file)).unwrap();
        assert!(!check(&p, "dsh_symlink").ok);
        assert!(!check(&p, "source_adapters").ok);
        assert!(apply_with_paths(&p, DshDesktop, false).is_err());
        dsh_source(&root);
    }
    fs::remove_dir_all(&src).unwrap();
    assert!(!check(&p, "dsh_symlink").ok);
    flock_core::fs_util::remove_dir_link(&slot).unwrap();
    fs::create_dir(&slot).unwrap();
    assert!(!check(&p, "dsh_symlink").ok);
    assert!(apply_with_paths(&p, DshDesktop, false).is_err());
}

#[test]
fn json_boolean_only_grants_pruning_of_the_immediate_parent() {
    let _sb = Sandbox::new();
    let path = &["mcp", "servers", "flock"];
    let patched =
        flock_installer::build_patched_json_bytes(br#"{"mcp":{}}"#, path, serde_json::json!({}))
            .unwrap();
    let (out, empty) = flock_installer::build_unpatched_json_bytes(&patched, path, true).unwrap();
    assert!(!empty);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
        serde_json::json!({"mcp":{}})
    );
}

#[test]
fn concurrent_backups_have_distinct_directories() {
    let sb = Sandbox::new();
    let dirs = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..12)
            .map(|_| {
                scope.spawn(|| flock_installer::stash::allocate_backup_dir(&sb.paths).unwrap())
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<std::collections::HashSet<_>>()
    });
    assert_eq!(dirs.len(), 12);
    assert!(dirs.iter().all(|p| p.is_dir()));
}

use flock_installer::{
    ApplyResult, DoctorCheck, FlockError, HarnessDescriptor, HarnessDetection,
    HarnessInstallerAdapter, InstallerAdapterRegistry, Result,
};

struct DoctorProbe(HarnessTarget);

impl HarnessInstallerAdapter for DoctorProbe {
    fn id(&self) -> &'static str {
        self.descriptor().id
    }
    fn descriptor(&self) -> HarnessDescriptor {
        *HarnessDescriptor::find_by_target(self.0).unwrap()
    }
    fn detect(&self, p: &InstallerPaths) -> Result<HarnessDetection> {
        flock_installer::BuiltinInstallerAdapter::new(self.descriptor()).detect(p)
    }
    fn apply(&self, _: &InstallerPaths, _: bool, _: Option<&Path>) -> Result<ApplyResult> {
        unreachable!()
    }
    fn rollback(&self, _: &InstallerPaths, _: bool, _: Option<&Path>) -> Result<ApplyResult> {
        unreachable!()
    }
    fn doctor(&self, _: &InstallerPaths) -> Result<Vec<DoctorCheck>> {
        if self.0 == Antigravity {
            return Err(FlockError::Storage("unavailable plugin".into()));
        }
        Ok(vec![DoctorCheck {
            name: "later_check".into(),
            ok: true,
            message: "ran".into(),
            target: Some(self.id().into()),
        }])
    }
}

#[test]
fn registered_doctor_error_keeps_later_and_global_checks() {
    let sb = Sandbox::new();
    let mut registry = InstallerAdapterRegistry::with_builtins();
    registry.register(Box::new(DoctorProbe(Antigravity)));
    registry.register(Box::new(DoctorProbe(DshDesktop)));
    assert_eq!(registry.all().len(), 9);
    let report = registry.doctor(&sb.paths).unwrap();
    assert!(report.checks.iter().any(|c| !c.ok
        && c.target.as_deref() == Some("antigravity")
        && c.message.contains("unavailable plugin")));
    for name in [
        "later_check",
        "source_adapters",
        "stash_state",
        "auth_token",
    ] {
        assert!(report.checks.iter().any(|c| c.name == name));
    }
}

fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut items = Vec::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_symlink() {
            let target = fs::read_link(&path).unwrap();
            items.push((path, target.into_os_string().into_encoded_bytes()));
        } else if path.is_dir() {
            items.extend(snapshot(&path));
            items.push((path, vec![]));
        } else {
            let bytes = fs::read(&path).unwrap();
            items.push((path, bytes));
        }
    }
    items.sort();
    items
}

#[test]
fn doctor_and_previews_do_not_mutate_the_sandbox() {
    let sb = Sandbox::new();
    dsh_source(sb.paths.repo_root.as_ref().unwrap());
    for installed in [false, true] {
        if installed {
            assert!(sb.apply(Antigravity));
            assert!(sb.apply(DshDesktop));
        }
        let before = snapshot(sb.root.path());
        let reg = InstallerAdapterRegistry::with_builtins();
        reg.doctor(&sb.paths).unwrap();
        reg.apply_target(&sb.paths, HarnessTarget::All, true)
            .unwrap();
        reg.rollback_target(&sb.paths, HarnessTarget::All, true)
            .unwrap();
        assert_eq!(snapshot(sb.root.path()), before);
    }
}

#[test]
fn injected_source_precedence_and_absolute_override() {
    use flock_installer::paths::{AdapterSource::*, resolve_adapter_root};
    let sb = Sandbox::new();
    let repo = sb.paths.repo_root.as_deref().unwrap();
    let cwd = repo.join("nested");
    let app = sb.root.path().join("Flock.app/Contents");
    let exe = app.join("MacOS/flock");
    let bundle = app.join("Resources");
    let manifest = repo.join("crates/flock-installer");
    dsh_source(&bundle);
    fs::create_dir_all(&cwd).unwrap();
    let resolve = |explicit: Option<&Path>, dir: Option<&Path>, executable: Option<&Path>| {
        resolve_adapter_root(explicit, dir, executable, Some(&manifest)).unwrap()
    };
    let (root, origin) = resolve(Some(Path::new("override")), Some(&cwd), Some(&exe));
    assert!(root.is_absolute());
    assert_eq!(root, cwd.join("override"));
    assert_eq!(origin, Explicit);
    assert_eq!(
        resolve(None, Some(&cwd), Some(&exe)),
        (repo.to_owned(), WorkingDirectory)
    );
    assert_eq!(resolve(None, None, Some(&exe)), (bundle, Bundle));
    assert_eq!(resolve(None, None, None), (repo.to_owned(), BuildTree));
    assert!(!check(&sb.paths, "source_adapters").ok);
    dsh_source(repo);
    assert!(check(&sb.paths, "source_adapters").ok);
    fs::remove_file(
        sb.paths
            .antigravity_adapter_src()
            .unwrap()
            .join("plugin.json"),
    )
    .unwrap();
    assert!(!check(&sb.paths, "source_adapters").ok);
}

#[test]
fn json_ancestor_history_preserves_each_preexisting_level() {
    let _sb = Sandbox::new();
    let path = &["mcp", "servers", "flock"];
    for (before, existed) in [
        (r#"{}"#, [false, false]),
        (r#"{"mcp":{}}"#, [true, false]),
        (r#"{"mcp":{"servers":{}}}"#, [true, true]),
    ] {
        let patched = flock_installer::build_patched_json_bytes(
            before.as_bytes(),
            path,
            serde_json::json!({}),
        )
        .unwrap();
        let (out, _) = flock_installer::guard::build_unpatched_json_bytes_with_ancestors(
            &patched, path, &existed,
        )
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&out).unwrap(),
            serde_json::from_str::<serde_json::Value>(before).unwrap()
        );
    }
}

#[test]
fn only_explicit_legacy_cleanup_unlinks_an_unmanaged_plugin() {
    let sb = Sandbox::new();
    let dest = sb.paths.antigravity_plugin_dest();
    let other = sb.root.path().join("unowned");
    fs::create_dir(&other).unwrap();
    link(&other, &dest);
    for dry in [true, false] {
        assert!(
            !rollback_with_paths(&sb.paths, HarnessTarget::All, dry)
                .unwrap()
                .changed
        );
        assert!(dest.exists());
    }
    assert!(sb.rollback(Antigravity));
    assert!(fs::symlink_metadata(dest).is_err());
    assert!(other.is_dir());
}

#[test]
fn recorded_target_conflict_survives_a_matching_checkout_and_registry_dispatch() {
    let mut sb = Sandbox::new();
    dsh_source(sb.paths.repo_root.as_ref().unwrap());
    assert!(sb.apply(DshDesktop));
    let slot = sb.paths.dsh_node_modules_link();
    flock_core::fs_util::remove_dir_link(&slot).unwrap();
    let alternate = sb.root.path().join("alternate");
    let other = dsh_source(&alternate);
    link(&other, &slot);
    sb.paths.repo_root = Some(alternate);
    assert!(!check(&sb.paths, "dsh_symlink").ok);
    let report = InstallerAdapterRegistry::with_builtins()
        .doctor(&sb.paths)
        .unwrap();
    let result = report
        .checks
        .iter()
        .find(|c| c.name == "dsh_symlink")
        .unwrap();
    assert!(!result.ok);
    assert!(result.message.contains("recorded"));
    assert!(result.message.contains("actual"));
    flock_core::fs_util::remove_dir_link(&slot).unwrap();
    assert!(!check(&sb.paths, "dsh_symlink").ok);
}

#[cfg(unix)]
#[test]
fn original_file_permissions_and_internal_symlink_survive_the_round_trip() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let sb = Sandbox::new();
    let dest = sb.paths.antigravity_plugin_dest();
    fs::create_dir_all(&dest).unwrap();
    let script = dest.join("script");
    fs::write(&script, b"executable").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
    symlink("script", dest.join("alias")).unwrap();
    assert!(sb.apply(Antigravity));
    assert!(sb.rollback(Antigravity));
    assert_eq!(
        fs::metadata(script).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(
        fs::read_link(dest.join("alias")).unwrap(),
        Path::new("script")
    );
}
