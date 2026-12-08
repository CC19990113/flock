use flock_adapter_dsh::{
    DSH_HARNESS_ID, DshAdapterStash, DshAssetProvider, DshInstallerAdapter,
    classify_dsh_processes, is_link_to,
};
use flock_assets::{AssetPaths, HarnessAssetProvider, McpTransport};
use flock_core::fs_util::create_dir_link;
use flock_installer::stash::load_stash;
use flock_installer::{HarnessInstallerAdapter, InstallerPaths};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;

fn setup_sandbox() -> (TempDir, InstallerPaths) {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = home.join(".gemini");
    let repo_root = tmp.path().join("repo");

    fs::create_dir_all(dsh_home.join("profiles").join("desktop")).unwrap();
    fs::create_dir_all(repo_root.join("adapters").join("dsh-plugin-flock").join("lib")).unwrap();
    fs::write(
        repo_root
            .join("adapters")
            .join("dsh-plugin-flock")
            .join("package.json"),
        br#"{"name":"dsh-plugin-flock","version":"0.1.0"}"#,
    )
    .unwrap();
    fs::write(
        repo_root
            .join("adapters")
            .join("dsh-plugin-flock")
            .join("lib")
            .join("host.js"),
        b"export const name = 'dsh-plugin-flock';\n",
    )
    .unwrap();

    let paths = InstallerPaths::for_sandbox(home, flock_home, dsh_home, gemini_home, repo_root);
    (tmp, paths)
}

#[test]
fn installer_rejects_unbuilt_adapter_with_build_hint() {
    let (_tmp, paths) = setup_sandbox();
    let host_js = paths.dsh_adapter_src().unwrap().join("lib").join("host.js");
    fs::remove_file(&host_js).unwrap();

    let adapter = DshInstallerAdapter::new();
    let err = adapter.apply(&paths, false, None).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("pnpm --dir adapters/dsh-plugin-flock build"),
        "expected build hint in error, got: {msg}"
    );

    let checks = adapter.doctor(&paths).unwrap();
    let src_check = checks
        .iter()
        .find(|c| c.name == "dsh_source_adapter")
        .expect("dsh_source_adapter check");
    assert!(!src_check.ok);
    assert!(
        src_check
            .message
            .contains("pnpm --dir adapters/dsh-plugin-flock build")
    );
}

#[test]
fn installer_apply_preserves_prior_symlink_and_restores_on_rollback() {
    let (tmp, paths) = setup_sandbox();
    let adapter = DshInstallerAdapter::new();

    // Create a pre-existing symlink pointing to a user's custom plugin checkout.
    let prior_target = tmp.path().join("user-custom-dsh-plugin");
    fs::create_dir_all(&prior_target).unwrap();
    fs::write(prior_target.join("package.json"), b"{}").unwrap();
    let link_path = paths.dsh_node_modules_link();
    create_dir_link(&prior_target, &link_path).unwrap();

    // Existing cordis.patch.yml WITHOUT trailing newline.
    let cordis_path = paths.dsh_cordis_patch_path();
    let original_cordis = b"- insert: [{ id: user-plugin, name: 'user-plugin' }]";
    fs::write(&cordis_path, original_cordis).unwrap();

    // Apply
    let apply_res = adapter.apply(&paths, false, None).unwrap();
    assert!(apply_res.changed);
    assert!(apply_res.needs_restart);
    assert!(apply_res.backup_path.is_some());
    assert!(is_link_to(&link_path, &paths.dsh_adapter_src().unwrap()));

    // Verify detect reports installed & applied, GUI-only
    let det = adapter.detect(&paths).unwrap();
    assert!(det.installed);
    assert!(det.applied);
    assert!(det.supports_gui);
    assert!(!det.supports_cli);

    // Verify stash persisted in both `adapters["dsh_desktop"]` and legacy `dsh_desktop`
    let stash = load_stash(&paths).unwrap();
    assert!(stash.dsh_desktop.is_some());
    let adapter_stash: DshAdapterStash =
        serde_json::from_value(stash.adapters.get(DSH_HARNESS_ID).unwrap().clone()).unwrap();
    assert!(adapter_stash.prior_symlink_target.is_some());
    assert!(!adapter_stash.cordis_had_trailing_newline);
    let orig_backup = adapter_stash.backup_dir.clone();
    assert!(orig_backup.is_some());

    // Idempotent second apply reports changed=false
    let second = adapter.apply(&paths, false, None).unwrap();
    assert!(!second.changed);

    // Simulate user appending extra YAML + trailing newline AFTER Flock's closing fence!
    let mut edited = fs::read(&cordis_path).unwrap();
    edited.extend_from_slice(b"- insert: [{ id: later-user-plugin, name: 'later-user-plugin' }]\n");
    fs::write(&cordis_path, &edited).unwrap();

    // Rollback must succeed cleanly (no trailing-newline bug!), restore prior_symlink_target,
    // and preserve both the original user line and the post-apply user line byte-for-byte.
    let rb = adapter.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(is_link_to(&link_path, &prior_target));

    let after_rb = fs::read(&cordis_path).unwrap();
    let expected = b"- insert: [{ id: user-plugin, name: 'user-plugin' }]\n- insert: [{ id: later-user-plugin, name: 'later-user-plugin' }]\n";
    assert_eq!(after_rb, expected);

    // Stash entries cleared on rollback
    let stash_after = load_stash(&paths).unwrap();
    assert!(stash_after.dsh_desktop.is_none());
    assert!(!stash_after.adapters.contains_key(DSH_HARNESS_ID));
}

#[test]
fn installer_doctor_checks_partial_install_and_reformatted_cordis_fence() {
    let (_tmp, paths) = setup_sandbox();
    let adapter = DshInstallerAdapter::new();

    // Apply cleanly first -> all doctor checks pass
    adapter.apply(&paths, false, None).unwrap();
    let checks = adapter.doctor(&paths).unwrap();
    assert!(
        checks.iter().all(|c| c.ok),
        "all checks should pass after apply: {checks:#?}"
    );

    // Simulate DSH reformatting the YAML inside the flock fence into block YAML
    let reformatted = "\
# >>> flock-managed >>>
- insert:
    - id: dsh-plugin-flock
      name: \"dsh-plugin-flock\"

# <<< flock-managed <<<
";
    fs::write(paths.dsh_cordis_patch_path(), reformatted).unwrap();
    let det = adapter.detect(&paths).unwrap();
    assert!(
        det.applied,
        "reformatted YAML inside flock fence must still detect as applied"
    );
    let checks_reformatted = adapter.doctor(&paths).unwrap();
    assert!(
        checks_reformatted.iter().all(|c| c.ok),
        "reformatted YAML inside fence should pass doctor: {checks_reformatted:#?}"
    );

    // Remove the fenced block while leaving symlink in place -> partial install mismatch!
    fs::write(paths.dsh_cordis_patch_path(), "- insert: []\n").unwrap();
    let checks_partial = adapter.doctor(&paths).unwrap();
    let partial = checks_partial
        .iter()
        .find(|c| c.name == "dsh_partial_install")
        .expect("expected dsh_partial_install check");
    assert!(!partial.ok);
    assert!(partial.message.contains("flock apply dsh"));

    // Process classification excludes `--no-open` background daemons
    assert!(classify_dsh_processes(&[
        "/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness".to_string()
    ]));
    assert!(!classify_dsh_processes(&[
        "/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness --profile larkqa --no-open".to_string()
    ]));
    assert!(classify_dsh_processes(&["DeepSeek Harness.exe".to_string()]));
}

#[test]
fn installer_deletes_created_cordis_on_rollback_and_detects_symlink_drift() {
    let (tmp, paths) = setup_sandbox();
    let adapter = DshInstallerAdapter::new();
    let cordis_path = paths.dsh_cordis_patch_path();
    assert!(!cordis_path.exists());

    // Apply when cordis.patch.yml did NOT exist -> creates it with fenced block
    let res = adapter.apply(&paths, false, None).unwrap();
    assert!(res.changed);
    assert!(cordis_path.is_file());

    // Replace symlink with another built dir -> doctor must report target drift
    let other_dir = tmp.path().join("other-dsh-plugin");
    fs::create_dir_all(other_dir.join("lib")).unwrap();
    fs::write(other_dir.join("package.json"), b"{}").unwrap();
    fs::write(other_dir.join("lib").join("host.js"), b"export {};").unwrap();
    flock_core::fs_util::remove_dir_link(&paths.dsh_node_modules_link()).unwrap();
    create_dir_link(&other_dir, &paths.dsh_node_modules_link()).unwrap();

    let checks = adapter.doctor(&paths).unwrap();
    let symlink_check = checks.iter().find(|c| c.name == "dsh_symlink").unwrap();
    assert!(!symlink_check.ok);
    assert!(symlink_check.message.contains("drifted"));

    // Re-apply repairs symlink drift and keeps `cordis_existed == false`
    let repaired = adapter.apply(&paths, false, None).unwrap();
    assert!(repaired.changed);
    assert!(is_link_to(
        &paths.dsh_node_modules_link(),
        &paths.dsh_adapter_src().unwrap()
    ));

    // Rollback deletes cordis.patch.yml because `!cordis_existed && restored.is_empty()`
    let rb = adapter.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(!cordis_path.exists());
    assert!(fs::symlink_metadata(paths.dsh_node_modules_link()).is_err());
}

#[test]
fn asset_provider_targets_and_host_bound_filters() {
    let (_tmp, installer_paths) = setup_sandbox();
    let provider = DshAssetProvider::new();
    let asset_paths = AssetPaths::for_sandbox(
        installer_paths.home_dir.clone(),
        installer_paths.flock_home.clone(),
        installer_paths.dsh_home.clone(),
        installer_paths.gemini_home.clone(),
        installer_paths.repo_root.clone().unwrap(),
    );

    assert_eq!(provider.peer_id(), "dsh");

    // Even if `cordis.patch.yml` exists, mcp_targets MUST be empty when no mcp.json exists
    fs::write(installer_paths.dsh_cordis_patch_path(), "[]\n").unwrap();
    assert!(provider.mcp_targets(&asset_paths).is_empty());

    // Create global and desktop profile mcp.json -> both appear with takeover_supported: true
    let global_mcp = installer_paths.dsh_home.join("mcp.json");
    let profile_mcp = installer_paths.dsh_profile_dir().join("mcp.json");
    fs::write(&global_mcp, br#"{"mcpServers":{}}"#).unwrap();
    fs::write(&profile_mcp, br#"{"mcpServers":{}}"#).unwrap();

    let targets = provider.mcp_targets(&asset_paths);
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].config_path, global_mcp);
    assert_eq!(targets[0].source_note.as_deref(), Some("DSH global mcp.json"));
    assert!(targets[0].takeover_supported);
    assert_eq!(targets[1].config_path, profile_mcp);
    assert_eq!(
        targets[1].source_note.as_deref(),
        Some("DSH desktop profile mcp.json")
    );
    assert!(targets[1].takeover_supported);
    assert!(
        !targets
            .iter()
            .any(|t| t.config_path.ends_with("cordis.patch.yml"))
    );

    // Skills: strictly `$DSH_HOME/skills`, NEVER `~/.agents/skills/`
    let canonical = provider.canonical_skill_dir(&asset_paths).unwrap();
    assert_eq!(canonical, installer_paths.dsh_home.join("skills"));
    let skill_targets = provider.skill_targets(&asset_paths);
    assert_eq!(skill_targets.len(), 1);
    assert_eq!(skill_targets[0].skills_dir, canonical);
    assert!(skill_targets[0].takeover_supported);

    // Host-bound MCP filtering
    let stdio = |cmd: &str, args: &[&str]| McpTransport::Stdio {
        command: cmd.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        env: BTreeMap::new(),
        cwd: None,
    };

    // Filtered cases
    assert!(provider.is_host_bound_mcp(&stdio("./local-mcp.js", &[]), None));
    assert!(provider.is_host_bound_mcp(&stdio("node", &["../helper.js"]), None));
    assert!(provider.is_host_bound_mcp(
        &stdio(
            "/Applications/DeepSeek Harness.app/Contents/Resources/runtime/bin/node",
            &["server.js"]
        ),
        None
    ));
    assert!(provider.is_host_bound_mcp(
        &stdio(r"C:\Users\dev\AppData\Local\Programs\DeepSeek Harness\DeepSeek Harness.exe", &[]),
        None
    ));
    assert!(provider.is_host_bound_mcp(
        &stdio(
            "node",
            &["/Users/admin/.dsh/profiles/desktop/node_modules/dsh-plugin-flock/lib/index.js"]
        ),
        None
    ));
    assert!(provider.is_host_bound_mcp(&stdio("dsh_cua", &[]), None));
    assert!(provider.is_host_bound_mcp(
        &stdio("npx", &["-y", "@deepseek-ai/dsh-mcp-client"]),
        None
    ));
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Http {
            url: "https://example.com/mcp".to_string(),
            headers: BTreeMap::new(),
        },
        Some(&json!({ "authProviderType": "deepseek_managed" }))
    ));
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Http {
            url: "https://example.com/mcp".to_string(),
            headers: BTreeMap::new(),
        },
        Some(&json!({ "oauth": true }))
    ));

    // Portable cases MUST pass
    assert!(!provider.is_host_bound_mcp(
        &stdio("npx", &["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]),
        None
    ));
    let mut auth_headers = BTreeMap::new();
    auth_headers.insert("Authorization".to_string(), "Bearer tok-123".to_string());
    assert!(!provider.is_host_bound_mcp(
        &McpTransport::Http {
            url: "https://example.com/mcp".to_string(),
            headers: auth_headers,
        },
        Some(&json!({ "oauth": true }))
    ));
}
