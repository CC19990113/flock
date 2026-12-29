use flock_installer::{
    FLOCK_BLOCK_END, FLOCK_BLOCK_START, HARNESS_REGISTRY, HarnessTarget, InstallerPaths,
    apply_with_paths, build_patched_cordis_bytes, build_patched_json_bytes,
    build_patched_toml_bytes, detect_with_paths, doctor_with_paths, has_flock_block,
    rollback_with_paths, verify_json_zero_interference, verify_toml_zero_interference,
    verify_zero_interference,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const REALISTIC_MAGPIE_CORDIS_PATCH: &str = r#"# Your patch layer for this dsh profile
- id: web-runtime
  config:
    openBrowser: false
    printUrl: true
    trustedHosts:
      - 'example.ts.net'
- id: openviking-memory-runtime
  config:
    endpoint: "http://127.0.0.1:1933"
    mcpEnabled: false
- id: dsh-connect-trae
  name: dsh-connect-trae
  config:
    regions:
      cn:
        pool:
          enabled: true
          targetModelId: deepseek-v4.1-flash
          memberAccountIds:
            - a0c56c354ea297a786606413
- id: agent-default-model # magpie
  config:
    provider: google-vertex
    model: gemini-4-neon
- insert:
    # magpie
    - id: magpie-mcp-magpie
      name: "@deepseek-ai/dsh-mcp-client"
      config:
        serverName: "magpie"
        transport: "streamable-http"
        url: "http://127.0.0.1:3425/mcp/magpie/hub/dsh"
"#;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn setup_sandbox_repo(root: &Path, built_dsh: bool) {
    let real_agy = repo_root().join("adapters").join("antigravity-flock");
    let sandbox_agy = root.join("adapters").join("antigravity-flock");
    copy_dir_recursive(&real_agy, &sandbox_agy);

    let sandbox_dsh = root.join("adapters").join("dsh-plugin-flock");
    fs::create_dir_all(&sandbox_dsh).unwrap();
    fs::write(
        sandbox_dsh.join("package.json"),
        r#"{"name":"dsh-plugin-flock","version":"0.1.0","type":"module"}"#,
    )
    .unwrap();
    if built_dsh {
        fs::create_dir_all(sandbox_dsh.join("lib")).unwrap();
        fs::write(sandbox_dsh.join("lib").join("host.js"), "export const name = 'dsh-plugin-flock';\n")
            .unwrap();
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
fn dsh_apply_idempotent_reapply_and_exact_byte_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = tmp.path().join("gemini");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    let profile_dir = dsh_home.join("profiles").join("desktop");
    fs::create_dir_all(&profile_dir).unwrap();
    let cordis_path = profile_dir.join("cordis.patch.yml");
    fs::write(&cordis_path, REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes()).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&cordis_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let paths = InstallerPaths::for_sandbox(home, flock_home.clone(), dsh_home, gemini_home, repo);

    // Dry-run must not mutate disk
    let dry = apply_with_paths(&paths, HarnessTarget::DshDesktop, true).unwrap();
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert!(dry.needs_restart);
    assert!(dry.diff_preview.contains(FLOCK_BLOCK_START));
    assert_eq!(
        fs::read(&cordis_path).unwrap(),
        REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes()
    );
    assert!(!paths.dsh_node_modules_link().exists());

    // Real apply
    let applied = apply_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.changed);
    assert!(applied.needs_restart);
    assert!(applied.backup_path.is_some());

    let patched_bytes = fs::read(&cordis_path).unwrap();
    assert!(has_flock_block(&patched_bytes));
    verify_zero_interference(REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes(), &patched_bytes).unwrap();
    assert!(fs::symlink_metadata(paths.dsh_node_modules_link())
        .unwrap()
        .file_type()
        .is_symlink());
    assert!(flock_home.join("stash.json").is_file());

    // Idempotent re-apply
    let reapply = apply_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    assert!(!reapply.changed);
    assert!(!reapply.needs_restart);
    assert_eq!(fs::read(&cordis_path).unwrap(), patched_bytes);

    // Rollback restores EXACT original bytes
    let rolled = rollback_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    assert!(rolled.changed);
    assert!(rolled.needs_restart);
    assert_eq!(
        fs::read(&cordis_path).unwrap(),
        REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes()
    );
    assert!(fs::symlink_metadata(paths.dsh_node_modules_link()).is_err());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&cordis_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn dsh_rollback_exact_bytes_when_no_trailing_newline() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    let dsh_home = tmp.path().join("dsh");
    let profile_dir = dsh_home.join("profiles").join("desktop");
    fs::create_dir_all(&profile_dir).unwrap();

    let original = b"- id: agent-default-model\n  config:\n    model: gemini-4-neon";
    let cordis_path = profile_dir.join("cordis.patch.yml");
    fs::write(&cordis_path, original).unwrap();

    let paths = InstallerPaths::for_sandbox(
        tmp.path().join("home"),
        tmp.path().join("flock"),
        dsh_home,
        tmp.path().join("gemini"),
        repo,
    );

    let res = apply_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    assert!(res.changed);
    let patched = fs::read(&cordis_path).unwrap();
    verify_zero_interference(original, &patched).unwrap();

    // Idempotent re-apply
    let reapply = apply_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    assert!(!reapply.changed);

    // Rollback must restore exact original bytes without trailing newline
    rollback_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    assert_eq!(fs::read(&cordis_path).unwrap(), original);
}

#[test]
fn verify_zero_interference_rejects_any_non_flock_byte_change() {
    let original = REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes();
    let valid_proposed = build_patched_cordis_bytes(original).unwrap();
    verify_zero_interference(original, &valid_proposed).unwrap();

    // Tamper 1: mutate a Magpie model name
    let tampered_model = String::from_utf8(valid_proposed.clone())
        .unwrap()
        .replace("gemini-4-neon", "gpt-5-hacked");
    assert!(verify_zero_interference(original, tampered_model.as_bytes()).is_err());

    // Tamper 2: mutate a single whitespace/comment byte outside the flock block
    let mut tampered_ws = valid_proposed.clone();
    tampered_ws[2] = b'X';
    assert!(verify_zero_interference(original, &tampered_ws).is_err());

    // Tamper 3: insert an extra blank line before the flock block
    let extra_newline = String::from_utf8(valid_proposed.clone())
        .unwrap()
        .replace(FLOCK_BLOCK_START, &format!("\n{FLOCK_BLOCK_START}"));
    assert!(verify_zero_interference(original, extra_newline.as_bytes()).is_err());

    // Tamper 4: unclosed flock block
    let unclosed = String::from_utf8(valid_proposed.clone())
        .unwrap()
        .replace(FLOCK_BLOCK_END, "# missing end");
    assert!(verify_zero_interference(original, unclosed.as_bytes()).is_err());

    // Tamper 5: stray closing fence
    let stray_end = format!("{REALISTIC_MAGPIE_CORDIS_PATCH}{FLOCK_BLOCK_END}\n");
    assert!(verify_zero_interference(original, stray_end.as_bytes()).is_err());
}

#[test]
fn antigravity_apply_never_touches_config_or_user_mcp_config() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    let gemini_home = tmp.path().join("gemini");
    let config_dir = gemini_home.join("config");
    fs::create_dir_all(&config_dir).unwrap();

    let user_config = br#"{"userSettings":{"theme":"dark"}}"#;
    let user_mcp = br#"{"mcpServers":{"existing":{"command":"node"}}}"#;
    fs::write(config_dir.join("config.json"), user_config).unwrap();
    fs::write(config_dir.join("mcp_config.json"), user_mcp).unwrap();

    let paths = InstallerPaths::for_sandbox(
        tmp.path().join("home"),
        tmp.path().join("flock"),
        tmp.path().join("dsh"),
        gemini_home.clone(),
        repo,
    );

    // Dry-run
    let dry = apply_with_paths(&paths, HarnessTarget::Antigravity, true).unwrap();
    assert!(dry.changed);
    assert!(!paths.antigravity_plugin_dest().exists());
    assert!(!paths.flock_home.join("auth.token").exists());

    // Apply
    let applied = apply_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(applied.changed);
    assert!(!applied.needs_restart);
    assert!(paths.antigravity_plugin_dest().join("plugin.json").is_file());
    assert!(paths.antigravity_plugin_dest().join("mcp_config.json").is_file());
    assert!(paths.antigravity_plugin_dest().join("rules/AGENTS.md").is_file());
    assert!(paths.antigravity_plugin_dest().join("skills/flock/SKILL.md").is_file());
    assert!(paths.antigravity_plugin_dest().join("assets/logo.svg").is_file());

    // Token must be generated in flock_home/auth.token and stdio bridge script wired in installed mcp_config.json
    let token_path = paths.flock_home.join("auth.token");
    assert!(token_path.is_file());
    let token = fs::read_to_string(&token_path).unwrap().trim().to_string();
    assert_eq!(token.len(), 64);
    let installed_mcp: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(paths.antigravity_plugin_dest().join("mcp_config.json")).unwrap(),
    )
    .unwrap();
    let expected_bridge = paths
        .antigravity_plugin_dest()
        .join("scripts")
        .join("flock-mcp-bridge.mjs");
    assert!(expected_bridge.is_file());
    assert_eq!(
        installed_mcp["mcpServers"]["flock"]["command"].as_str(),
        Some("node")
    );
    assert_eq!(
        installed_mcp["mcpServers"]["flock"]["args"][0].as_str(),
        Some(expected_bridge.to_string_lossy().as_ref())
    );
    assert!(installed_mcp["mcpServers"]["flock"]["url"].is_null());

    // User config files must remain byte-for-byte untouched
    assert_eq!(fs::read(config_dir.join("config.json")).unwrap(), user_config);
    assert_eq!(fs::read(config_dir.join("mcp_config.json")).unwrap(), user_mcp);

    // Re-apply idempotency
    let reapply = apply_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(!reapply.changed);

    // Rollback
    let rolled = rollback_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(rolled.changed);
    assert!(!paths.antigravity_plugin_dest().exists());
    assert_eq!(fs::read(config_dir.join("config.json")).unwrap(), user_config);
    assert_eq!(fs::read(config_dir.join("mcp_config.json")).unwrap(), user_mcp);
}

#[test]
fn detect_all_and_doctor_in_sandbox() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    let home = tmp.path().join("home");
    let gemini_home = tmp.path().join("gemini");
    fs::create_dir_all(&gemini_home).unwrap();

    let dsh_home = tmp.path().join("dsh");
    fs::create_dir_all(dsh_home.join("profiles").join("desktop")).unwrap();
    fs::write(
        dsh_home.join("profiles").join("desktop").join("cordis.patch.yml"),
        REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes(),
    )
    .unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        tmp.path().join("flock"),
        dsh_home,
        gemini_home,
        repo,
    );

    let initial = detect_with_paths(&paths).unwrap();
    assert_eq!(initial.len(), 9);
    assert!(initial.iter().all(|d| !d.phase2), "all harnesses must have phase2=false");
    let agy = initial.iter().find(|d| d.id == "antigravity").unwrap();
    assert!(agy.installed && !agy.applied);
    let dsh = initial.iter().find(|d| d.id == "dsh_desktop").unwrap();
    assert!(dsh.installed && !dsh.applied);
    let claude = initial.iter().find(|d| d.id == "claude").unwrap();
    assert!(!claude.installed && !claude.applied && claude.supports_gui && claude.supports_cli);
    let grok = initial.iter().find(|d| d.id == "grok").unwrap();
    assert!(!grok.installed && !grok.applied && grok.supports_gui && grok.supports_cli);
    let cbcn = initial.iter().find(|d| d.id == "codebuddy_cn").unwrap();
    assert!(!cbcn.installed && !cbcn.applied && !cbcn.phase2);
    assert!(cbcn.supports_gui && cbcn.supports_cli);
    let zcode = initial.iter().find(|d| d.id == "zcode").unwrap();
    assert!(!zcode.installed && !zcode.applied && !zcode.phase2);
    assert!(zcode.supports_gui && zcode.supports_cli);
    let qoder = initial.iter().find(|d| d.id == "qoder").unwrap();
    assert!(!qoder.installed && !qoder.applied && !qoder.phase2);
    assert!(qoder.supports_gui && qoder.supports_cli);
    let kimi = initial.iter().find(|d| d.id == "kimi").unwrap();
    assert!(!kimi.installed && !kimi.applied && !kimi.phase2);
    assert!(!kimi.supports_gui && kimi.supports_cli);
    let pi = initial.iter().find(|d| d.id == "pi").unwrap();
    assert!(!pi.installed && !pi.applied && !pi.phase2);
    assert!(!pi.supports_gui && pi.supports_cli);

    let res = apply_with_paths(&paths, HarnessTarget::All, false).unwrap();
    assert!(res.changed);
    assert!(res.needs_restart);

    let after = detect_with_paths(&paths).unwrap();
    assert!(after.iter().find(|d| d.id == "antigravity").unwrap().applied);
    assert!(after.iter().find(|d| d.id == "dsh_desktop").unwrap().applied);

    let report = doctor_with_paths(&paths).unwrap();
    assert!(
        report.checks.iter().all(|c| c.ok),
        "expected all doctor checks ok, got: {:?}",
        report.checks
    );

    rollback_with_paths(&paths, HarnessTarget::All, false).unwrap();
    let rolled = detect_with_paths(&paths).unwrap();
    assert!(!rolled.iter().find(|d| d.id == "antigravity").unwrap().applied);
    assert!(!rolled.iter().find(|d| d.id == "dsh_desktop").unwrap().applied);
}

#[test]
fn antigravity_adapter_conforms_strictly_to_plugin_spec() {
    let adapter = repo_root().join("adapters").join("antigravity-flock");

    let plugin_raw = fs::read_to_string(adapter.join("plugin.json")).unwrap();
    let plugin_json: serde_json::Value = serde_json::from_str(&plugin_raw).unwrap();
    let obj = plugin_json.as_object().unwrap();

    let allowed: BTreeSet<&str> = [
        "$schema",
        "name",
        "description",
        "logo",
        "suggestedPrompts",
        "displayName",
        "version",
        "author",
        "homepage",
        "repository",
        "license",
        "keywords",
        "skills",
        "extensions",
        "disabled",
    ]
    .into_iter()
    .collect();
    for key in obj.keys() {
        assert!(
            allowed.contains(key.as_str()),
            "unexpected top-level key in plugin.json: {key}"
        );
    }
    assert_eq!(obj.get("name").and_then(|v| v.as_str()), Some("flock"));
    assert_eq!(obj.get("displayName").and_then(|v| v.as_str()), Some("Flock"));
    assert_eq!(
        obj.get("logo").and_then(|v| v.as_str()),
        Some("assets/logo.svg")
    );
    let prompts = obj
        .get("suggestedPrompts")
        .and_then(|v| v.as_array())
        .unwrap();
    assert!(prompts.len() <= 3 && !prompts.is_empty());

    let mcp_raw = fs::read_to_string(adapter.join("mcp_config.json")).unwrap();
    let mcp_json: serde_json::Value = serde_json::from_str(&mcp_raw).unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["flock"]["command"].as_str(),
        Some("node")
    );
    assert_eq!(
        mcp_json["mcpServers"]["flock"]["args"][0].as_str(),
        Some("./scripts/flock-mcp-bridge.mjs")
    );
    assert!(adapter.join("scripts").join("flock-mcp-bridge.mjs").is_file());

    let agents_md = fs::read_to_string(adapter.join("rules").join("AGENTS.md")).unwrap();
    assert!(
        !agents_md.trim_start().starts_with("---"),
        "rules/AGENTS.md must NOT contain YAML frontmatter"
    );

    let skill_md = fs::read_to_string(adapter.join("skills").join("flock").join("SKILL.md")).unwrap();
    assert!(skill_md.starts_with("---\n"));
    assert!(skill_md.contains("flock agy register-env"));
    assert!(skill_md.contains("flock wait-inbox"));

    let logo = fs::read_to_string(adapter.join("assets").join("logo.svg")).unwrap();
    assert!(logo.contains("<svg") && logo.contains("</svg>"));
}

#[test]
fn doctor_reports_unbuilt_dsh_adapter_when_lib_host_missing() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, false);

    let dsh_home = tmp.path().join("dsh");
    let profile_dir = dsh_home.join("profiles").join("desktop");
    fs::create_dir_all(&profile_dir).unwrap();
    fs::write(
        profile_dir.join("cordis.patch.yml"),
        REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes(),
    )
    .unwrap();

    let paths = InstallerPaths::for_sandbox(
        tmp.path().join("home"),
        tmp.path().join("flock"),
        dsh_home,
        tmp.path().join("gemini"),
        repo,
    );

    apply_with_paths(&paths, HarnessTarget::DshDesktop, false).unwrap();
    let report = doctor_with_paths(&paths).unwrap();
    let dsh_check = report
        .checks
        .iter()
        .find(|c| c.name == "dsh_symlink")
        .unwrap();
    assert!(!dsh_check.ok, "expected doctor to flag missing lib/host.js");
}

#[test]
fn json_and_toml_zero_interference_guards_reject_tampered_writes() {
    // 1. JSON guard tests
    let orig_json = br#"{
  "z_first": 1,
  "a_second": "keep",
  "mcpServers": {
    "existing": { "command": "node" }
  }
}
"#;
    let valid_json = build_patched_json_bytes(
        orig_json,
        &["mcpServers", "flock"],
        serde_json::json!({"type": "http", "url": "http://127.0.0.1:47200/mcp?peer=claude&token=abc"}),
    )
    .unwrap();
    verify_json_zero_interference(orig_json, &valid_json, &["mcpServers", "flock"]).unwrap();

    // Tamper 1: mutate unrelated key
    let tampered_val = String::from_utf8(valid_json.clone())
        .unwrap()
        .replace("\"keep\"", "\"mutated\"");
    assert!(
        verify_json_zero_interference(orig_json, tampered_val.as_bytes(), &["mcpServers", "flock"])
            .is_err()
    );

    // Tamper 2: inject unauthorized sibling MCP server
    let tampered_sibling = br#"{
  "z_first": 1,
  "a_second": "keep",
  "mcpServers": {
    "existing": { "command": "node" },
    "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=claude&token=abc" },
    "rogue": { "command": "evil" }
  }
}
"#;
    assert!(
        verify_json_zero_interference(orig_json, tampered_sibling, &["mcpServers", "flock"])
            .is_err()
    );

    // Tamper 3: reorder unrelated top-level keys (preserve_order violation)
    let reordered_json = br#"{
  "a_second": "keep",
  "z_first": 1,
  "mcpServers": {
    "existing": { "command": "node" },
    "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=claude&token=abc" }
  }
}
"#;
    assert!(
        verify_json_zero_interference(orig_json, reordered_json, &["mcpServers", "flock"]).is_err()
    );

    // 2. TOML guard tests
    let orig_toml = br#"# Important user header comment
model = "o3"

# Keep this comment too
[mcp_servers.node_repl]
command = "node"
"#;
    let valid_toml = build_patched_toml_bytes(
        orig_toml,
        &["mcp_servers", "flock"],
        &[(
            "url",
            "http://127.0.0.1:47200/mcp?peer=codex&token=abc".to_string(),
        )],
    )
    .unwrap();
    verify_toml_zero_interference(orig_toml, &valid_toml, &["mcp_servers", "flock"]).unwrap();

    // Tamper 1: mutate unrelated model key
    let tampered_toml_model = String::from_utf8(valid_toml.clone())
        .unwrap()
        .replace("model = \"o3\"", "model = \"hacked\"");
    assert!(
        verify_toml_zero_interference(
            orig_toml,
            tampered_toml_model.as_bytes(),
            &["mcp_servers", "flock"]
        )
        .is_err()
    );

    // Tamper 2: strip a user comment outside [mcp_servers.flock]
    let stripped_comment = String::from_utf8(valid_toml.clone())
        .unwrap()
        .replace("# Important user header comment\n", "");
    assert!(
        verify_toml_zero_interference(
            orig_toml,
            stripped_comment.as_bytes(),
            &["mcp_servers", "flock"]
        )
        .is_err()
    );

    // Tamper 3: add an unauthorized sibling table
    let extra_table = format!(
        "{}\n[mcp_servers.rogue]\ncommand = \"evil\"\n",
        String::from_utf8(valid_toml).unwrap()
    );
    assert!(
        verify_toml_zero_interference(
            orig_toml,
            extra_table.as_bytes(),
            &["mcp_servers", "flock"]
        )
        .is_err()
    );
}

#[test]
fn all_harnesses_apply_token_wiring_and_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = tmp.path().join("gemini");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    // Seed both supported harnesses in sandbox
    fs::create_dir_all(gemini_home.join("antigravity")).unwrap();
    fs::create_dir_all(dsh_home.join("profiles").join("desktop")).unwrap();
    fs::write(
        dsh_home.join("profiles").join("desktop").join("cordis.patch.yml"),
        REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes(),
    )
    .unwrap();

    // Seed a pre-existing auth.token
    fs::create_dir_all(&flock_home).unwrap();
    let known_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    fs::write(flock_home.join("auth.token"), format!("{known_token}\n")).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home.clone(),
        dsh_home,
        gemini_home.clone(),
        repo,
    );

    assert_eq!(HARNESS_REGISTRY.len(), 9);
    assert_eq!(
        HARNESS_REGISTRY.iter().find(|d| d.id == "codebuddy_cn").unwrap().cli_binary,
        Some("buddycn")
    );
    assert_eq!(
        HARNESS_REGISTRY.iter().find(|d| d.id == "zcode").unwrap().cli_binary,
        Some("zcode")
    );
    assert_eq!(
        HARNESS_REGISTRY.iter().find(|d| d.id == "qoder").unwrap().cli_binary,
        Some("qoder")
    );
    assert_eq!(
        HARNESS_REGISTRY.iter().find(|d| d.id == "kimi").unwrap().cli_binary,
        Some("kimi")
    );
    assert_eq!(
        HARNESS_REGISTRY.iter().find(|d| d.id == "pi").unwrap().cli_binary,
        Some("pi")
    );

    // Apply all detected harnesses at once
    let res = apply_with_paths(&paths, HarnessTarget::All, false).unwrap();
    assert!(res.changed);

    let dets = detect_with_paths(&paths).unwrap();
    assert_eq!(dets.len(), 9);
    for id in ["antigravity", "dsh_desktop"] {
        let d = dets.iter().find(|d| d.id == id).unwrap();
        assert!(d.installed, "expected {} installed", d.id);
        assert!(d.applied, "expected {} applied", d.id);
        assert!(!d.phase2, "expected {} phase2=false", d.id);
    }
    let claude = dets.iter().find(|d| d.id == "claude").unwrap();
    assert!(!claude.installed && !claude.applied && !claude.phase2);
    assert!(claude.supports_gui && claude.supports_cli);
    let grok = dets.iter().find(|d| d.id == "grok").unwrap();
    assert!(!grok.installed && !grok.applied && !grok.phase2);
    assert!(grok.supports_gui && grok.supports_cli);

    // Verify Antigravity plugin stdio bridge is wired and auth.token remains intact
    assert_eq!(
        fs::read_to_string(paths.flock_home.join("auth.token"))
            .unwrap()
            .trim(),
        known_token
    );
    assert!(
        fs::read_to_string(paths.antigravity_plugin_dest().join("mcp_config.json"))
            .unwrap()
            .contains("flock-mcp-bridge.mjs")
    );

    // Doctor must pass across all supported harnesses
    let report = doctor_with_paths(&paths).unwrap();
    assert!(
        report.checks.iter().all(|c| c.ok),
        "expected all doctor checks ok, got: {:?}",
        report.checks
    );
    for expected_check in [
        "antigravity_plugin",
        "dsh_symlink",
        "dsh_cordis_patch",
        "stash_state",
        "auth_token",
    ] {
        assert!(
            report.checks.iter().any(|c| c.name == expected_check),
            "missing doctor check {expected_check}"
        );
    }

    // Rollback all cleanly
    let rb = rollback_with_paths(&paths, HarnessTarget::All, false).unwrap();
    assert!(rb.changed);
    let after_rb = detect_with_paths(&paths).unwrap();
    for d in &after_rb {
        assert!(!d.applied, "expected {} rolled back", d.id);
    }
}

#[test]
fn detect_flags_stale_auth_token_and_reapply_resyncs() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let gemini_home = tmp.path().join("gemini");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&gemini_home).unwrap();
    fs::create_dir_all(&flock_home).unwrap();

    let tok1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let tok2 = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    fs::write(flock_home.join("auth.token"), format!("{tok1}\n")).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        tmp.path().join("dsh"),
        gemini_home,
        repo,
    );

    apply_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();

    let dets_v1 = detect_with_paths(&paths).unwrap();
    assert!(dets_v1.iter().find(|d| d.id == "antigravity").unwrap().applied);

    // Stdio bridge reads auth.token dynamically -> rotating token keeps applied=true!
    fs::write(flock_home.join("auth.token"), format!("{tok2}\n")).unwrap();
    let dets_stdio_rotated = detect_with_paths(&paths).unwrap();
    let agy_stdio = dets_stdio_rotated.iter().find(|d| d.id == "antigravity").unwrap();
    assert!(agy_stdio.applied);
    assert!(!agy_stdio.details.contains("token_stale=true"));

    // Legacy HTTP url mcp_config.json still flags token_stale=true on rotation and resyncs on re-apply
    fs::write(
        paths
            .repo_root
            .as_deref()
            .unwrap()
            .join("adapters")
            .join("antigravity-flock")
            .join("mcp_config.json"),
        r#"{"mcpServers":{"flock":{"url":"http://127.0.0.1:47200/mcp?peer=antigravity"}}}"#,
    )
    .unwrap();
    fs::write(flock_home.join("auth.token"), format!("{tok1}\n")).unwrap();
    apply_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();
    fs::write(flock_home.join("auth.token"), format!("{tok2}\n")).unwrap();
    let dets_stale = detect_with_paths(&paths).unwrap();
    let agy_stale = dets_stale.iter().find(|d| d.id == "antigravity").unwrap();
    assert!(!agy_stale.applied);
    assert!(agy_stale.details.contains("token_stale=true"));

    // Re-applying syncs the new token and clears stale status
    apply_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();
    let dets_v2 = detect_with_paths(&paths).unwrap();
    assert!(dets_v2.iter().find(|d| d.id == "antigravity").unwrap().applied);
}

#[test]
fn resolves_bundled_adapters_from_macos_app_resources() {
    let tmp = TempDir::new().unwrap();
    let app_contents = tmp.path().join("Flock.app").join("Contents");
    let exe = app_contents.join("MacOS").join("flock");
    let resources = app_contents.join("Resources");

    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::write(&exe, b"binary").unwrap();
    fs::create_dir_all(resources.join("adapters").join("antigravity-flock")).unwrap();
    fs::create_dir_all(resources.join("adapters").join("dsh-plugin-flock")).unwrap();

    let resolved = flock_installer::paths::resolve_adapters_root_from_exe(&exe);
    assert_eq!(resolved.as_deref(), Some(resources.as_path()));
}

#[test]
fn detects_cli_via_extra_bin_dirs_when_path_env_is_none() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("extra-bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    #[cfg(windows)]
    fs::write(bin_dir.join("agy.exe"), "MZ").unwrap();
    #[cfg(not(windows))]
    fs::write(bin_dir.join("agy"), "#!/bin/sh\n").unwrap();

    let mut paths = InstallerPaths::for_sandbox(
        home,
        tmp.path().join("flock"),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        tmp.path().join("repo"),
    );
    assert!(paths.path_env.is_none());
    paths.extra_bin_dirs = vec![bin_dir.clone()];

    let dets = detect_with_paths(&paths).unwrap();
    let agy = dets.iter().find(|d| d.id == "antigravity").unwrap();
    assert!(agy.installed);
    assert!(agy.details.contains("bin="));
    assert!(agy.details.contains(&bin_dir.display().to_string()));
}

#[test]
fn applied_dry_run_preview_shows_written_flock_config_for_all_harnesses() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = tmp.path().join("gemini");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    fs::create_dir_all(dsh_home.join("profiles").join("desktop").join("node_modules")).unwrap();
    fs::create_dir_all(&gemini_home).unwrap();

    let paths = InstallerPaths::for_sandbox(home, flock_home, dsh_home, gemini_home, repo);

    for target in [HarnessTarget::Antigravity, HarnessTarget::DshDesktop] {
        let applied = apply_with_paths(&paths, target, false).unwrap();
        assert!(applied.changed);

        let dry = apply_with_paths(&paths, target, true).unwrap();
        assert!(!dry.changed, "re-running dry-run for {target:?} should report !changed");
        assert!(
            !dry.diff_preview.is_empty(),
            "applied dry-run for {target:?} must show written Flock config"
        );
    }

    let agy_dry = apply_with_paths(&paths, HarnessTarget::Antigravity, true).unwrap();
    assert!(agy_dry.diff_preview.contains("mcp_config.json"));
    assert!(agy_dry.diff_preview.contains("flock-mcp-bridge.mjs"));

    let dsh_dry = apply_with_paths(&paths, HarnessTarget::DshDesktop, true).unwrap();
    assert!(dsh_dry.diff_preview.contains(FLOCK_BLOCK_START));
    assert!(dsh_dry.diff_preview.contains("dsh-plugin-flock"));
}
