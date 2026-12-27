use flock_adapter_dsh::{
    DSH_HARNESS_ID, DshAdapterStash, DshAssetProvider, DshInstallerAdapter, classify_dsh_processes,
    is_link_to,
};
use flock_assets::{
    AdoptMcpRequest, AssetPaths, HarnessAssetProvider, McpConfigFormat, McpTransport,
    RollbackMcpRequest, adopt_mcp, rollback_mcp, scan_unmanaged_mcps,
};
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
    fs::create_dir_all(
        repo_root
            .join("adapters")
            .join("dsh-plugin-flock")
            .join("lib"),
    )
    .unwrap();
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
    assert!(classify_dsh_processes(
        &["DeepSeek Harness.exe".to_string()]
    ));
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

    // When `cordis.patch.yml` exists (and no mcp.json exists), it is exposed via `DshCordisPatch`
    let cordis_patch = installer_paths.dsh_cordis_patch_path();
    fs::write(&cordis_patch, "[]\n").unwrap();
    let cordis_only = provider.mcp_targets(&asset_paths);
    assert_eq!(cordis_only.len(), 1);
    assert_eq!(cordis_only[0].config_path, cordis_patch);
    assert_eq!(cordis_only[0].format, McpConfigFormat::DshCordisPatch);
    assert!(cordis_only[0].takeover_supported);

    // Create global and desktop profile mcp.json -> all 3 appear with takeover_supported: true
    let global_mcp = installer_paths.dsh_home.join("mcp.json");
    let profile_mcp = installer_paths.dsh_profile_dir().join("mcp.json");
    fs::write(&global_mcp, br#"{"mcpServers":{}}"#).unwrap();
    fs::write(&profile_mcp, br#"{"mcpServers":{}}"#).unwrap();

    let targets = provider.mcp_targets(&asset_paths);
    assert_eq!(targets.len(), 3);
    assert_eq!(targets[0].config_path, global_mcp);
    assert_eq!(
        targets[0].source_note.as_deref(),
        Some("DSH global mcp.json")
    );
    assert!(targets[0].takeover_supported);
    assert_eq!(targets[1].config_path, profile_mcp);
    assert_eq!(
        targets[1].source_note.as_deref(),
        Some("DSH desktop profile mcp.json")
    );
    assert!(targets[1].takeover_supported);
    assert_eq!(targets[2].config_path, cordis_patch);
    assert_eq!(targets[2].format, McpConfigFormat::DshCordisPatch);
    assert!(targets[2].takeover_supported);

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
        &stdio(
            r"C:\Users\dev\AppData\Local\Programs\DeepSeek Harness\DeepSeek Harness.exe",
            &[]
        ),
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
    assert!(
        provider.is_host_bound_mcp(&stdio("npx", &["-y", "@deepseek-ai/dsh-mcp-client"]), None)
    );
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
        &stdio(
            "npx",
            &["-y", "@modelcontextprotocol/server-filesystem", "/tmp"]
        ),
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

#[test]
fn cordis_patch_byte_exact_mcp_takeover_and_magpie_stub_cleanup() {
    use std::sync::Arc;

    let (_tmp, installer_paths) = setup_sandbox();
    let asset_paths = AssetPaths::for_sandbox(
        installer_paths.home_dir.clone(),
        installer_paths.flock_home.clone(),
        installer_paths.dsh_home.clone(),
        installer_paths.gemini_home.clone(),
        installer_paths.repo_root.clone().unwrap(),
    )
    .with_provider(Arc::new(DshAssetProvider::new()));

    let cordis_path = installer_paths.dsh_cordis_patch_path();
    let initial_cordis = "\
- id: agent-default-model # keep verbatim
  config:
    provider: deepseek-account
    model: deepseek-flash

# adx_report comment preserved verbatim
- insert:
    - id: mcp-adx-report
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: adx_report
        transport: stdio
        command: '/usr/local/bin/node'
        args:
          - '/Users/admin/www/adx-report-mcp/dist/index.js'
        cwd: '/Users/admin/www/adx-report-mcp'

- insert:
    - id: sibling-portable
      name: \"@deepseek-ai/dsh-mcp-client\"
      config:
        serverName: docs_helper
        transport: http
        url: https://docs.example.com/mcp
    - id: host-cua
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: dsh_cua
        transport: stdio
        command: dsh_cua

- insert:
    # magpie
    - id: magpie-mcp-magpie
      name: \"@deepseek-ai/dsh-mcp-client\"
      config:
        serverName: \"magpie\"
        transport: \"streamable-http\"
        url: \"http://127.0.0.1:3425/mcp/magpie/hub/dsh\"

# >>> flock-managed >>>
- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]
# <<< flock-managed <<<
";
    fs::write(&cordis_path, initial_cordis).unwrap();

    // Also stage an external:magpie `library.json` entry (`magpie-image`)
    let magpie_lib = installer_paths
        .home_dir
        .join(".config")
        .join("magpie")
        .join("library.json");
    fs::create_dir_all(magpie_lib.parent().unwrap()).unwrap();
    fs::write(
        &magpie_lib,
        json!({
            "servers": [
                {
                    "id": "magpie-image",
                    "command": "/usr/local/bin/magpie",
                    "args": ["mcp", "image"]
                }
            ]
        })
        .to_string(),
    )
    .unwrap();

    // 1. Scan discovers portable `adx_report` & `docs_helper` & `magpie-image`,
    //    filtering out host-bound `dsh_cua` AND competing local stub `magpie` (:3425).
    let discovered = scan_unmanaged_mcps(&asset_paths).unwrap();
    let ids: Vec<&str> = discovered.iter().map(|g| g.id.as_str()).collect();
    assert!(ids.contains(&"adx_report"));
    assert!(ids.contains(&"docs_helper"));
    assert!(ids.contains(&"magpie-image"));
    assert!(!ids.contains(&"dsh_cua"));
    assert!(!ids.contains(&"magpie"));

    // 2. Adopt `adx_report` from `cordis.patch.yml` -> byte-exact removal, non-MCP & fence untouched
    adopt_mcp(
        &asset_paths,
        AdoptMcpRequest {
            server_id: "adx_report".to_string(),
            source_harness: "dsh".to_string(),
            source_config_path: Some(cordis_path.display().to_string()),
            enabled_peers: ["dsh".to_string(), "antigravity".to_string()]
                .into_iter()
                .collect(),
            take_over_harnesses: vec!["dsh".to_string()],
            dry_run: false,
        },
    )
    .unwrap();

    let after_adx = fs::read_to_string(&cordis_path).unwrap();
    assert!(!after_adx.contains("mcp-adx-report"));
    assert!(after_adx.contains("provider: deepseek-account"));
    assert!(after_adx.contains("# adx_report comment preserved verbatim"));
    assert!(after_adx.contains("# >>> flock-managed >>>\n- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]\n# <<< flock-managed <<<"));
    assert!(after_adx.contains("serverName: docs_helper"));
    assert!(after_adx.contains("serverName: dsh_cua"));

    // 3. Rollback `adx_report` -> cleanly restores block right before `# >>> flock-managed >>>`
    rollback_mcp(
        &asset_paths,
        RollbackMcpRequest {
            server_id: Some("adx_report".to_string()),
            harness: Some("dsh".to_string()),
            source_config_path: Some(cordis_path.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    let after_adx_rb = fs::read_to_string(&cordis_path).unwrap();
    assert!(after_adx_rb.contains("serverName: adx_report"));
    assert!(after_adx_rb.contains("# >>> flock-managed >>>\n- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]\n# <<< flock-managed <<<"));

    // 4. Adopt `magpie-image` from `external:magpie` -> automatically retires `:3425` Magpie stub!
    let dry = adopt_mcp(
        &asset_paths,
        AdoptMcpRequest {
            server_id: "magpie-image".to_string(),
            source_harness: "external:magpie".to_string(),
            source_config_path: Some(magpie_lib.display().to_string()),
            enabled_peers: ["dsh".to_string(), "antigravity".to_string()]
                .into_iter()
                .collect(),
            take_over_harnesses: vec!["external:magpie".to_string()],
            dry_run: true,
        },
    )
    .unwrap();
    assert!(
        dry.actions
            .iter()
            .any(|a| a.harness == "dsh" && a.summary.contains("Magpie hub stub")),
        "dry-run must preview DSH Magpie hub stub retirement: {:#?}",
        dry.actions
    );

    adopt_mcp(
        &asset_paths,
        AdoptMcpRequest {
            server_id: "magpie-image".to_string(),
            source_harness: "external:magpie".to_string(),
            source_config_path: Some(magpie_lib.display().to_string()),
            enabled_peers: ["dsh".to_string(), "antigravity".to_string()]
                .into_iter()
                .collect(),
            take_over_harnesses: vec!["external:magpie".to_string()],
            dry_run: false,
        },
    )
    .unwrap();

    let after_magpie = fs::read_to_string(&cordis_path).unwrap();
    assert!(!after_magpie.contains("magpie-mcp-magpie"));
    assert!(!after_magpie.contains("3425/mcp/magpie/hub/dsh"));
    assert!(after_magpie.contains("- id: agent-default-model # keep verbatim"));
    assert!(after_magpie.contains("serverName: docs_helper"));
    assert!(after_magpie.contains("serverName: adx_report"));
    assert!(after_magpie.contains("# >>> flock-managed >>>\n- insert: [{ id: dsh-plugin-flock, name: 'dsh-plugin-flock' }]\n# <<< flock-managed <<<"));

    // 5. Rollback `magpie` stub restores it losslessly
    rollback_mcp(
        &asset_paths,
        RollbackMcpRequest {
            server_id: Some("magpie".to_string()),
            harness: Some("dsh".to_string()),
            source_config_path: Some(cordis_path.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    let after_magpie_rb = fs::read_to_string(&cordis_path).unwrap();
    assert!(after_magpie_rb.contains("magpie-mcp-magpie"));
    assert!(after_magpie_rb.contains("http://127.0.0.1:3425/mcp/magpie/hub/dsh"));
}

#[cfg(unix)]
#[test]
fn installer_apply_and_rollback_handle_app_bundle_symlink_targets_without_bypassing_redlines() {
    let (tmp, paths) = setup_sandbox();
    let adapter = DshInstallerAdapter::new();

    // Stage an app-bundled adapter inside `<tmp>/Flock.app/Contents/Resources/adapters/dsh-plugin-flock`
    let app_adapter_src = tmp
        .path()
        .join("Flock.app")
        .join("Contents")
        .join("Resources")
        .join("adapters")
        .join("dsh-plugin-flock");
    fs::create_dir_all(app_adapter_src.join("lib")).unwrap();
    fs::write(
        app_adapter_src.join("package.json"),
        br#"{"name":"dsh-plugin-flock","version":"0.2.12"}"#,
    )
    .unwrap();
    fs::write(
        app_adapter_src.join("lib").join("host.js"),
        b"export const name = 'dsh-plugin-flock';\n",
    )
    .unwrap();

    let app_paths = InstallerPaths::for_sandbox(
        paths.home_dir.clone(),
        paths.flock_home.clone(),
        paths.dsh_home.clone(),
        paths.gemini_home.clone(),
        tmp.path()
            .join("Flock.app")
            .join("Contents")
            .join("Resources"),
    );

    // 1a. Apply pointing into `<tmp>/Flock.app/Contents/Resources/adapters/dsh-plugin-flock`
    let first_apply = adapter.apply(&app_paths, false, None).unwrap();
    assert!(first_apply.changed);
    let link_path = app_paths.dsh_node_modules_link();
    assert!(is_link_to(&link_path, &app_adapter_src));

    // 1b. Re-apply same target (with existing symlink pointing into Flock.app) succeeds idempotently
    let reapply_same = adapter.apply(&app_paths, false, None).unwrap();
    assert!(!reapply_same.changed);
    assert!(is_link_to(&link_path, &app_adapter_src));

    // 1c. Switch existing Flock.app symlink to a new source dir (`paths`) via `apply`
    let switch_res = adapter.apply(&paths, false, None).unwrap();
    assert!(switch_res.changed);
    assert!(is_link_to(&link_path, &paths.dsh_adapter_src().unwrap()));

    // Reset back to Flock.app target and test rollback directly against the Flock.app symlink
    let switch_back = adapter.apply(&app_paths, false, None).unwrap();
    assert!(switch_back.changed);
    assert!(is_link_to(&link_path, &app_adapter_src));

    let rb = adapter.rollback(&app_paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(fs::symlink_metadata(&link_path).is_err());

    // 2. A symlink *inside* `<tmp>/Flock.app/Contents/Resources/node_modules/dsh-plugin-flock`
    //    MUST still be rejected.
    let app_resources = tmp
        .path()
        .join("Flock.app")
        .join("Contents")
        .join("Resources");
    let app_nm = app_resources.join("node_modules");
    fs::create_dir_all(&app_nm).unwrap();
    let inside_app_link = app_nm.join("dsh-plugin-flock");
    create_dir_link(&paths.dsh_adapter_src().unwrap(), &inside_app_link).unwrap();
    let app_layout = DshLayout::from_roots(paths.home_dir.clone(), app_resources.clone());
    assert!(app_layout.is_forbidden_symlink_slot(&inside_app_link));

    let inside_app_dsh_paths = InstallerPaths::for_sandbox(
        paths.home_dir.clone(),
        paths.flock_home.clone(),
        tmp.path().join("dsh-in-app"),
        paths.gemini_home.clone(),
        paths.repo_root.clone().unwrap(),
    );
    let inside_app_profile = inside_app_dsh_paths.dsh_profile_dir();
    fs::create_dir_all(&inside_app_profile).unwrap();
    let app_profiles_dir = app_resources.join("profiles").join("desktop");
    fs::create_dir_all(app_profiles_dir.join("node_modules")).unwrap();
    let symlinked_dsh_nm = inside_app_profile.join("node_modules");
    create_dir_link(&app_profiles_dir.join("node_modules"), &symlinked_dsh_nm).unwrap();
    create_dir_link(&app_adapter_src, &symlinked_dsh_nm.join("dsh-plugin-flock")).unwrap();
    let err_inside = adapter
        .apply(&inside_app_dsh_paths, false, None)
        .unwrap_err();
    assert!(
        err_inside
            .to_string()
            .contains("Refusing to modify forbidden path"),
        "expected PermissionDenied for symlink inside Flock.app, got: {err_inside}"
    );

    // 3. A symlink at `cordis.patch.yml -> <tmp>/Flock.app/Contents/Resources/foo` MUST still be rejected!
    let (_tmp3, cordis_attack_paths) = setup_sandbox();
    let cordis_attack_target = app_resources.join("foo");
    fs::write(&cordis_attack_target, b"- insert: []\n").unwrap();
    std::os::unix::fs::symlink(
        &cordis_attack_target,
        cordis_attack_paths.dsh_cordis_patch_path(),
    )
    .unwrap();
    let err_cordis_apply = adapter
        .apply(&cordis_attack_paths, false, None)
        .unwrap_err();
    assert!(
        err_cordis_apply
            .to_string()
            .contains("Refusing to modify forbidden path"),
        "expected PermissionDenied for symlinked cordis.patch.yml on apply, got: {err_cordis_apply}"
    );
    let err_cordis_rb = adapter
        .rollback(&cordis_attack_paths, false, None)
        .unwrap_err();
    assert!(
        err_cordis_rb
            .to_string()
            .contains("Refusing to modify forbidden path"),
        "expected PermissionDenied for symlinked cordis.patch.yml on rollback, got: {err_cordis_rb}"
    );
}
