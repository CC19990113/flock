use flock_installer::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, FLOCK_BLOCK_END, FLOCK_BLOCK_START, HARNESS_REGISTRY,
    HarnessTarget, InstallerPaths, apply_with_paths, build_patched_cordis_bytes,
    build_patched_json_bytes, build_patched_toml_bytes, detect_with_paths, doctor_with_paths,
    has_flock_block, json_array_contains_all, rollback_with_paths,
    verify_json_allowlist_zero_interference, verify_json_zero_interference,
    verify_toml_zero_interference, verify_zero_interference,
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

    // Token must be generated in flock_home/auth.token and wired into installed mcp_config.json
    let token_path = paths.flock_home.join("auth.token");
    assert!(token_path.is_file());
    let token = fs::read_to_string(&token_path).unwrap().trim().to_string();
    assert_eq!(token.len(), 64);
    let installed_mcp: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(paths.antigravity_plugin_dest().join("mcp_config.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        installed_mcp["mcpServers"]["flock"]["url"].as_str(),
        Some(format!("http://127.0.0.1:47200/mcp?peer=antigravity&token={token}").as_str())
    );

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
    fs::create_dir_all(home.join(".claude")).unwrap();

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
    assert_eq!(initial.len(), 6);
    assert!(initial.iter().all(|d| !d.phase2), "all 6 harnesses must have phase2=false");
    let agy = initial.iter().find(|d| d.id == "antigravity").unwrap();
    assert!(agy.installed && !agy.applied);
    let dsh = initial.iter().find(|d| d.id == "dsh_desktop").unwrap();
    assert!(dsh.installed && !dsh.applied);
    let claude = initial.iter().find(|d| d.id == "claude").unwrap();
    assert!(claude.installed && !claude.applied);
    let codex = initial.iter().find(|d| d.id == "codex").unwrap();
    assert!(!codex.installed && !codex.applied);

    let res = apply_with_paths(&paths, HarnessTarget::All, false).unwrap();
    assert!(res.changed);
    assert!(res.needs_restart);

    let after = detect_with_paths(&paths).unwrap();
    assert!(after.iter().find(|d| d.id == "antigravity").unwrap().applied);
    assert!(after.iter().find(|d| d.id == "dsh_desktop").unwrap().applied);
    assert!(after.iter().find(|d| d.id == "claude").unwrap().applied);
    assert!(!after.iter().find(|d| d.id == "codex").unwrap().applied);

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
    assert!(!rolled.iter().find(|d| d.id == "claude").unwrap().applied);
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
        mcp_json["mcpServers"]["flock"]["url"].as_str(),
        Some("http://127.0.0.1:47200/mcp?peer=antigravity")
    );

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
fn claude_code_apply_idempotent_reapply_dry_run_and_byte_exact_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);
    fs::create_dir_all(&home).unwrap();

    // Realistic ~/.claude.json with specific key order & custom formatting (4-space indent, no trailing newline)
    let original_claude_json = br#"{
    "theme": "dark",
    "numStartups": 42,
    "mcpServers": {
        "codegraph": {
            "type": "stdio",
            "command": "codegraph-mcp",
            "args": ["--serve"]
        }
    },
    "userID": "user-123"
}"#;
    let claude_path = home.join(".claude.json");
    fs::write(&claude_path, original_claude_json).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&claude_path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    // Dry-run does not mutate disk or create auth.token
    let dry = apply_with_paths(&paths, HarnessTarget::ClaudeCode, true).unwrap();
    assert!(dry.dry_run && dry.changed);
    assert!(dry.diff_preview.contains("flock"));
    assert_eq!(fs::read(&claude_path).unwrap(), original_claude_json);
    assert!(!flock_home.join("auth.token").exists());

    // Real apply
    let applied = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(!applied.dry_run && applied.changed);
    assert!(applied.backup_path.is_some());

    let token = fs::read_to_string(flock_home.join("auth.token"))
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(token.len(), 64);

    let patched_bytes = fs::read(&claude_path).unwrap();
    verify_json_zero_interference(
        original_claude_json,
        &patched_bytes,
        &["mcpServers", "flock"],
    )
    .unwrap();

    let patched_val: serde_json::Value = serde_json::from_slice(&patched_bytes).unwrap();
    let keys: Vec<&str> = patched_val
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, vec!["theme", "numStartups", "mcpServers", "userID"]);
    assert_eq!(
        patched_val["mcpServers"]["flock"]["type"].as_str(),
        Some("http")
    );
    assert_eq!(
        patched_val["mcpServers"]["flock"]["url"].as_str(),
        Some(format!("http://127.0.0.1:47200/mcp?peer=claude&token={token}").as_str())
    );
    assert_eq!(
        patched_val["mcpServers"]["codegraph"]["command"].as_str(),
        Some("codegraph-mcp")
    );

    // Idempotent re-apply
    let reapply = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(!reapply.changed);
    assert_eq!(fs::read(&claude_path).unwrap(), patched_bytes);

    // Detection & Doctor
    let dets = detect_with_paths(&paths).unwrap();
    let claude_det = dets.iter().find(|d| d.id == "claude").unwrap();
    assert!(claude_det.installed && claude_det.applied && !claude_det.phase2);
    let report = doctor_with_paths(&paths).unwrap();
    assert!(
        report.checks.iter().all(|c| c.ok),
        "doctor failed: {:?}",
        report.checks
    );

    // Rollback restores EXACT original bytes (including 4-space indent and no trailing newline) + mode
    let rolled = rollback_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(rolled.changed);
    assert_eq!(fs::read(&claude_path).unwrap(), original_claude_json);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&claude_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn codex_toml_preserves_comments_whitespace_and_post_apply_user_edits() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    let codex_dir = home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let original_toml = r#"# Codex user configuration — DO NOT TOUCH
model = "o3" # favorite model
model_reasoning_effort = "high"

# Existing MCP server with custom comments
[mcp_servers.node_repl]
command = "node"
args = ["--experimental-repl"]

# Provider table must stay byte-identical
[model_providers.custom]
name = "Custom"
base_url = "https://example.invalid/v1"
"#;
    let codex_path = codex_dir.join("config.toml");
    fs::write(&codex_path, original_toml).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    // Dry-run leaves file untouched
    let dry = apply_with_paths(&paths, HarnessTarget::Codex, true).unwrap();
    assert!(dry.dry_run && dry.changed);
    assert!(dry.diff_preview.contains("[mcp_servers.flock]"));
    assert_eq!(fs::read_to_string(&codex_path).unwrap(), original_toml);

    // Apply
    let applied = apply_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    assert!(applied.changed);
    let token = fs::read_to_string(flock_home.join("auth.token"))
        .unwrap()
        .trim()
        .to_string();

    let patched_str = fs::read_to_string(&codex_path).unwrap();
    assert!(patched_str.contains("# Codex user configuration — DO NOT TOUCH"));
    assert!(patched_str.contains("model = \"o3\" # favorite model"));
    assert!(patched_str.contains("# Existing MCP server with custom comments"));
    assert!(patched_str.contains("# Provider table must stay byte-identical"));
    assert!(patched_str.contains("[mcp_servers.flock]"));
    assert!(patched_str.contains(&format!(
        "url = \"http://127.0.0.1:47200/mcp?peer=codex&token={token}\""
    )));
    verify_toml_zero_interference(
        original_toml.as_bytes(),
        patched_str.as_bytes(),
        &["mcp_servers", "flock"],
    )
    .unwrap();

    // Idempotent re-apply
    let reapply = apply_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    assert!(!reapply.changed);
    assert_eq!(fs::read_to_string(&codex_path).unwrap(), patched_str);

    // Rollback (untouched since apply) restores exact original bytes!
    let rolled = rollback_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    assert!(rolled.changed);
    assert_eq!(fs::read_to_string(&codex_path).unwrap(), original_toml);

    // Now re-apply, then simulate user editing config.toml AFTER apply!
    apply_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    let after_apply = fs::read_to_string(&codex_path).unwrap();
    let user_edited = format!(
        "{}\n# Post-apply user server\n[mcp_servers.user_tool]\ncommand = \"my-tool\"\n",
        after_apply.replace("model = \"o3\"", "model = \"o4-mini\"")
    );
    fs::write(&codex_path, &user_edited).unwrap();

    // Rollback must NOT clobber post-apply user edits; only [mcp_servers.flock] is removed!
    rollback_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    let after_rb = fs::read_to_string(&codex_path).unwrap();
    assert!(!after_rb.contains("mcp_servers.flock"));
    assert!(after_rb.contains("model = \"o4-mini\" # favorite model"));
    assert!(after_rb.contains("# Post-apply user server"));
    assert!(after_rb.contains("[mcp_servers.user_tool]"));
    assert!(after_rb.contains("command = \"my-tool\""));
}

#[test]
fn opencode_apply_rollback_and_jsonc_non_interference() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    let oc_dir = home.join(".config").join("opencode");
    fs::create_dir_all(&oc_dir).unwrap();

    // Case 1: opencode.jsonc with comments exists, opencode.json does NOT exist.
    // Flock must NEVER strip comments from opencode.jsonc; instead it creates opencode.json.
    let jsonc_content = b"{\n  // user comment in jsonc\n  \"$schema\": \"https://opencode.ai/config.json\"\n}\n";
    let jsonc_path = oc_dir.join("opencode.jsonc");
    let json_path = oc_dir.join("opencode.json");
    fs::write(&jsonc_path, jsonc_content).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    let applied = apply_with_paths(&paths, HarnessTarget::OpenCode, false).unwrap();
    assert!(applied.changed);
    assert!(json_path.is_file());
    assert_eq!(fs::read(&jsonc_path).unwrap(), jsonc_content);

    let token = fs::read_to_string(flock_home.join("auth.token"))
        .unwrap()
        .trim()
        .to_string();
    let oc_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&json_path).unwrap()).unwrap();
    assert_eq!(oc_val["mcp"]["flock"]["type"].as_str(), Some("remote"));
    assert_eq!(oc_val["mcp"]["flock"]["enabled"].as_bool(), Some(true));
    assert_eq!(
        oc_val["mcp"]["flock"]["url"].as_str(),
        Some(format!("http://127.0.0.1:47200/mcp?peer=opencode&token={token}").as_str())
    );

    // Rollback deletes the newly created opencode.json and keeps opencode.jsonc untouched!
    let rolled = rollback_with_paths(&paths, HarnessTarget::OpenCode, false).unwrap();
    assert!(rolled.changed);
    assert!(!json_path.exists());
    assert_eq!(fs::read(&jsonc_path).unwrap(), jsonc_content);

    // Case 2: existing opencode.json with provider config
    let existing_oc = br#"{
  "$schema": "https://opencode.ai/config.json",
  "provider": {
    "my-provider": { "name": "Demo" }
  }
}
"#;
    fs::write(&json_path, existing_oc).unwrap();
    apply_with_paths(&paths, HarnessTarget::OpenCode, false).unwrap();
    let patched = fs::read(&json_path).unwrap();
    verify_json_zero_interference(existing_oc, &patched, &["mcp", "flock"]).unwrap();

    rollback_with_paths(&paths, HarnessTarget::OpenCode, false).unwrap();
    assert_eq!(fs::read(&json_path).unwrap(), existing_oc);
}

#[test]
fn gemini_cli_targets_settings_json_never_antigravity_config_and_handles_new_file_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let gemini_home = tmp.path().join("gemini");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    // Pre-populate Antigravity's ~/.gemini/config/config.json — MUST NEVER BE TOUCHED!
    let agy_cfg_dir = gemini_home.join("config");
    fs::create_dir_all(&agy_cfg_dir).unwrap();
    let agy_cfg_bytes = br#"{"antigravityOnly":true,"doNotTouch":"redline"}"#;
    let agy_cfg_path = agy_cfg_dir.join("config.json");
    fs::write(&agy_cfg_path, agy_cfg_bytes).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        tmp.path().join("dsh"),
        gemini_home.clone(),
        repo,
    );

    // Apply Gemini CLI when ~/.gemini/settings.json does NOT exist yet
    let settings_path = gemini_home.join("settings.json");
    assert!(!settings_path.exists());
    let applied = apply_with_paths(&paths, HarnessTarget::GeminiCli, false).unwrap();
    assert!(applied.changed);
    assert!(settings_path.is_file());
    assert_eq!(fs::read(&agy_cfg_path).unwrap(), agy_cfg_bytes);

    let token = fs::read_to_string(flock_home.join("auth.token"))
        .unwrap()
        .trim()
        .to_string();
    let val: serde_json::Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    assert_eq!(
        val["mcpServers"]["flock"]["httpUrl"].as_str(),
        Some(format!("http://127.0.0.1:47200/mcp?peer=gemini&token={token}").as_str())
    );

    // Rollback deletes newly created settings.json when user made no other edits
    rollback_with_paths(&paths, HarnessTarget::GeminiCli, false).unwrap();
    assert!(!settings_path.exists());
    assert_eq!(fs::read(&agy_cfg_path).unwrap(), agy_cfg_bytes);

    // Re-apply, then user adds their own setting to the newly created settings.json
    apply_with_paths(&paths, HarnessTarget::GeminiCli, false).unwrap();
    let mut cur: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    cur.as_object_mut()
        .unwrap()
        .insert("theme".to_string(), serde_json::json!("GitHub"));
    fs::write(&settings_path, serde_json::to_vec_pretty(&cur).unwrap()).unwrap();

    // Rollback must remove ONLY mcpServers.flock and keep user's "theme" setting (NOT delete the file!)
    rollback_with_paths(&paths, HarnessTarget::GeminiCli, false).unwrap();
    assert!(settings_path.is_file());
    let after_rb: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    assert_eq!(after_rb["theme"].as_str(), Some("GitHub"));
    assert!(after_rb.get("mcpServers").is_none());
    assert_eq!(fs::read(&agy_cfg_path).unwrap(), agy_cfg_bytes);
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
fn v1_stash_backwards_compatibility_and_all_six_harnesses_token_wiring() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = tmp.path().join("gemini");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    // Seed all 6 harnesses in sandbox
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
    fs::create_dir_all(gemini_home.join("antigravity")).unwrap();
    fs::create_dir_all(gemini_home.join("tmp")).unwrap();
    fs::create_dir_all(dsh_home.join("profiles").join("desktop")).unwrap();
    fs::write(
        dsh_home.join("profiles").join("desktop").join("cordis.patch.yml"),
        REALISTIC_MAGPIE_CORDIS_PATCH.as_bytes(),
    )
    .unwrap();

    // Seed a legacy v1 stash.json (without config_harnesses) AND a pre-existing auth.token
    fs::create_dir_all(&flock_home).unwrap();
    let v1_stash = r#"{
  "version": 1,
  "antigravity": null,
  "dsh_desktop": null
}
"#;
    fs::write(flock_home.join("stash.json"), v1_stash).unwrap();
    let known_token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    fs::write(flock_home.join("auth.token"), format!("{known_token}\n")).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home.clone(),
        dsh_home,
        gemini_home.clone(),
        repo,
    );

    assert_eq!(HARNESS_REGISTRY.len(), 6);

    // Apply all 6 detected harnesses at once
    let res = apply_with_paths(&paths, HarnessTarget::All, false).unwrap();
    assert!(res.changed);

    let dets = detect_with_paths(&paths).unwrap();
    assert_eq!(dets.len(), 6);
    for d in &dets {
        assert!(d.installed, "expected {} installed", d.id);
        assert!(d.applied, "expected {} applied", d.id);
        assert!(!d.phase2, "expected {} phase2=false", d.id);
    }

    // Verify known_token was wired into every MCP config
    assert!(
        fs::read_to_string(home.join(".claude.json"))
            .unwrap()
            .contains(&format!("peer=claude&token={known_token}"))
    );
    assert!(
        fs::read_to_string(home.join(".codex").join("config.toml"))
            .unwrap()
            .contains(&format!("peer=codex&token={known_token}"))
    );
    assert!(
        fs::read_to_string(home.join(".config").join("opencode").join("opencode.json"))
            .unwrap()
            .contains(&format!("peer=opencode&token={known_token}"))
    );
    assert!(
        fs::read_to_string(gemini_home.join("settings.json"))
            .unwrap()
            .contains(&format!("peer=gemini&token={known_token}"))
    );

    // Doctor must pass across all 6 harnesses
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
        "claude_config",
        "codex_config",
        "opencode_config",
        "gemini_config",
        "stash_state",
        "auth_token",
    ] {
        assert!(
            report.checks.iter().any(|c| c.name == expected_check),
            "missing doctor check {expected_check}"
        );
    }

    // Rollback all 6 cleanly
    let rb = rollback_with_paths(&paths, HarnessTarget::All, false).unwrap();
    assert!(rb.changed);
    let after_rb = detect_with_paths(&paths).unwrap();
    for d in &after_rb {
        assert!(!d.applied, "expected {} rolled back", d.id);
    }
}

#[test]
fn edge_cases_toml_no_trailing_newline_token_rotation_and_json_post_apply_user_edits() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);

    // 1. Codex config.toml with inline comment, NO [mcp_servers], NO trailing newline
    let codex_dir = home.join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_path = codex_dir.join("config.toml");
    let orig_codex = b"# top\nmodel = \"o3\" # inline keep";
    fs::write(&codex_path, orig_codex).unwrap();

    // 2. Claude config with existing unrelated key
    let claude_path = home.join(".claude.json");
    let orig_claude = br#"{"theme":"light","userID":"u1"}"#;
    fs::write(&claude_path, orig_claude).unwrap();

    fs::create_dir_all(&flock_home).unwrap();
    let tok1 = "1111111111111111111111111111111111111111111111111111111111111111";
    let tok2 = "2222222222222222222222222222222222222222222222222222222222222222";
    fs::write(flock_home.join("auth.token"), format!("{tok1}\n")).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    // Apply both with tok1
    apply_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();

    let codex_v1 = fs::read_to_string(&codex_path).unwrap();
    assert!(codex_v1.contains("# top"));
    assert!(codex_v1.contains("model = \"o3\" # inline keep"));
    assert!(codex_v1.contains(&format!("token={tok1}")));

    // Rotate auth.token -> tok2 and re-apply both (in-place update)
    fs::write(flock_home.join("auth.token"), format!("{tok2}\n")).unwrap();
    let codex_rot = apply_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    assert!(codex_rot.changed);
    let claude_rot = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(claude_rot.changed);

    let codex_v2 = fs::read_to_string(&codex_path).unwrap();
    assert!(codex_v2.contains("model = \"o3\" # inline keep"));
    assert!(codex_v2.contains(&format!("token={tok2}")));
    assert!(!codex_v2.contains(tok1));

    let claude_v2 = fs::read_to_string(&claude_path).unwrap();
    assert!(claude_v2.contains(&format!("token={tok2}")));
    assert!(!claude_v2.contains(tok1));

    // Codex untouched outside flock -> rollback restores exact original bytes (no trailing newline!)
    rollback_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    assert_eq!(fs::read(&codex_path).unwrap(), orig_codex);

    // Claude edited by user AFTER apply -> rollback removes ONLY mcpServers.flock, preserving user edits!
    let mut claude_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&claude_path).unwrap()).unwrap();
    claude_val["theme"] = serde_json::json!("dark");
    claude_val["mcpServers"]["userServer"] = serde_json::json!({"command": "uvx"});
    fs::write(&claude_path, serde_json::to_vec_pretty(&claude_val).unwrap()).unwrap();

    rollback_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    let claude_after_rb: serde_json::Value =
        serde_json::from_slice(&fs::read(&claude_path).unwrap()).unwrap();
    assert_eq!(claude_after_rb["theme"].as_str(), Some("dark"));
    assert_eq!(
        claude_after_rb["mcpServers"]["userServer"]["command"].as_str(),
        Some("uvx")
    );
    assert!(claude_after_rb["mcpServers"].get("flock").is_none());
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
    fs::write(home.join(".claude.json"), "{}\n").unwrap();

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
    apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();

    let dets_v1 = detect_with_paths(&paths).unwrap();
    assert!(dets_v1.iter().find(|d| d.id == "antigravity").unwrap().applied);
    assert!(dets_v1.iter().find(|d| d.id == "claude").unwrap().applied);

    // Rotate auth.token without re-applying yet -> detect must report applied=false + token_stale=true
    fs::write(flock_home.join("auth.token"), format!("{tok2}\n")).unwrap();
    let dets_stale = detect_with_paths(&paths).unwrap();
    let agy_stale = dets_stale.iter().find(|d| d.id == "antigravity").unwrap();
    let claude_stale = dets_stale.iter().find(|d| d.id == "claude").unwrap();
    assert!(!agy_stale.applied);
    assert!(agy_stale.details.contains("token_stale=true"));
    assert!(!claude_stale.applied);
    assert!(claude_stale.details.contains("token_stale=true"));

    // Re-applying syncs the new token and clears stale status
    apply_with_paths(&paths, HarnessTarget::Antigravity, false).unwrap();
    apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    let dets_v2 = detect_with_paths(&paths).unwrap();
    assert!(dets_v2.iter().find(|d| d.id == "antigravity").unwrap().applied);
    assert!(dets_v2.iter().find(|d| d.id == "claude").unwrap().applied);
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
    fs::write(bin_dir.join("claude.exe"), "MZ").unwrap();
    #[cfg(not(windows))]
    fs::write(bin_dir.join("claude"), "#!/bin/sh\n").unwrap();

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
    let claude = dets.iter().find(|d| d.id == "claude").unwrap();
    assert!(claude.installed);
    assert!(claude.details.contains("bin="));
    assert!(claude.details.contains(&bin_dir.display().to_string()));
}

#[test]
fn custom_config_dirs_detect_apply_and_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let custom_claude = tmp.path().join("custom-claude");
    let custom_codex = tmp.path().join("custom-codex");
    let custom_opencode = tmp.path().join("custom-opencode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&flock_home).unwrap();
    fs::create_dir_all(&custom_claude).unwrap();
    fs::create_dir_all(&custom_codex).unwrap();
    fs::create_dir_all(&custom_opencode).unwrap();

    fs::write(custom_claude.join(".claude.json"), "{}\n").unwrap();
    fs::write(custom_codex.join("config.toml"), "model = \"o3\"\n").unwrap();
    fs::write(custom_opencode.join("opencode.json"), "{}\n").unwrap();
    fs::write(
        flock_home.join("auth.token"),
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc\n",
    )
    .unwrap();

    let mut paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home,
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        tmp.path().join("repo"),
    );
    paths.claude_config_dir = Some(custom_claude.clone());
    paths.codex_home = Some(custom_codex.clone());
    paths.opencode_config_dir = Some(custom_opencode.clone());

    let dets_before = detect_with_paths(&paths).unwrap();
    for id in ["claude", "codex", "opencode"] {
        let det = dets_before.iter().find(|d| d.id == id).unwrap();
        assert!(det.installed, "{id} should be detected via custom dir");
        assert!(!det.applied, "{id} should not be applied yet");
    }

    apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    apply_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    apply_with_paths(&paths, HarnessTarget::OpenCode, false).unwrap();

    // Default home paths must remain untouched
    assert!(!home.join(".claude.json").exists());
    assert!(!home.join(".codex").exists());
    assert!(!home.join(".config").join("opencode").exists());

    let dets_after = detect_with_paths(&paths).unwrap();
    for id in ["claude", "codex", "opencode"] {
        assert!(
            dets_after.iter().find(|d| d.id == id).unwrap().applied,
            "{id} should be applied in custom dir"
        );
    }

    rollback_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    rollback_with_paths(&paths, HarnessTarget::Codex, false).unwrap();
    rollback_with_paths(&paths, HarnessTarget::OpenCode, false).unwrap();

    assert_eq!(fs::read_to_string(custom_claude.join(".claude.json")).unwrap(), "{}\n");
    assert_eq!(
        fs::read_to_string(custom_codex.join("config.toml")).unwrap(),
        "model = \"o3\"\n"
    );
    assert_eq!(fs::read_to_string(custom_opencode.join("opencode.json")).unwrap(), "{}\n");
}

#[test]
fn gemini_cli_detects_tmp_or_oauth_without_antigravity_false_positive() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gemini_home = tmp.path().join("gemini");
    fs::create_dir_all(&home).unwrap();
    // Only Antigravity config + antigravity-cli exist inside gemini_home -> must NOT mark Gemini CLI installed
    fs::create_dir_all(gemini_home.join("config")).unwrap();
    fs::create_dir_all(gemini_home.join("antigravity")).unwrap();
    fs::create_dir_all(gemini_home.join("antigravity-cli")).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        tmp.path().join("flock"),
        tmp.path().join("dsh"),
        gemini_home.clone(),
        tmp.path().join("repo"),
    );

    let dets_agy_only = detect_with_paths(&paths).unwrap();
    assert!(dets_agy_only.iter().find(|d| d.id == "antigravity").unwrap().installed);
    assert!(!dets_agy_only.iter().find(|d| d.id == "gemini").unwrap().installed);

    // Creating ~/.gemini/tmp marks Gemini CLI installed
    fs::create_dir_all(gemini_home.join("tmp")).unwrap();
    let dets_with_tmp = detect_with_paths(&paths).unwrap();
    assert!(dets_with_tmp.iter().find(|d| d.id == "gemini").unwrap().installed);

    // Removing tmp and adding oauth_creds.json also marks Gemini CLI installed
    fs::remove_dir_all(gemini_home.join("tmp")).unwrap();
    fs::write(gemini_home.join("oauth_creds.json"), "{}").unwrap();
    let dets_with_oauth = detect_with_paths(&paths).unwrap();
    assert!(dets_with_oauth.iter().find(|d| d.id == "gemini").unwrap().installed);
}

#[test]
fn claude_settings_allowlist_apply_detect_doctor_and_rollback_preserve_user_settings() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);
    fs::create_dir_all(home.join(".claude")).unwrap();

    fs::write(home.join(".claude.json"), "{\"theme\":\"dark\"}\n").unwrap();
    let original_settings = br#"{
  "theme": "dark",
  "model": "sonnet[1m]",
  "permissions": {
    "allow": [
      "Bash(git status)"
    ],
    "deny": [
      "Bash(rm -rf *)"
    ]
  }
}"#;
    let settings_path = home.join(".claude").join("settings.json");
    fs::write(&settings_path, original_settings).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home,
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    // Dry-run does not mutate disk
    let dry = apply_with_paths(&paths, HarnessTarget::ClaudeCode, true).unwrap();
    assert!(dry.changed);
    assert!(dry.diff_preview.contains("mcpServers"));
    assert!(dry.diff_preview.contains("mcp__flock__flock_roster"));
    assert_eq!(fs::read(&settings_path).unwrap(), original_settings);

    // Real apply
    let applied = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(applied.changed);
    let patched_settings = fs::read(&settings_path).unwrap();
    assert!(json_array_contains_all(
        &patched_settings,
        &["permissions", "allow"],
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES
    ));
    verify_json_allowlist_zero_interference(
        original_settings,
        &patched_settings,
        &["permissions", "allow"],
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
    )
    .unwrap();

    // Idempotent re-apply
    let reapply = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(!reapply.changed);
    assert_eq!(fs::read(&settings_path).unwrap(), patched_settings);

    // Post-apply user edit: add another allow entry and top-level key
    let mut edited_val: serde_json::Value = serde_json::from_slice(&patched_settings).unwrap();
    edited_val["language"] = serde_json::json!("chinese");
    edited_val["permissions"]["allow"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!("Bash(cargo test)"));
    fs::write(&settings_path, serde_json::to_vec_pretty(&edited_val).unwrap()).unwrap();

    // Rollback preserves user edits (before & after apply) while stripping all 9 mcp__flock__* entries
    let rb = rollback_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(rb.changed);
    let after_rb: serde_json::Value =
        serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    assert_eq!(after_rb["theme"], "dark");
    assert_eq!(after_rb["model"], "sonnet[1m]");
    assert_eq!(after_rb["language"], "chinese");
    assert_eq!(
        after_rb["permissions"]["allow"],
        serde_json::json!(["Bash(git status)", "Bash(cargo test)"])
    );
    assert_eq!(
        after_rb["permissions"]["deny"],
        serde_json::json!(["Bash(rm -rf *)"])
    );
}

#[test]
fn claude_detect_and_doctor_flag_missing_permissions_and_apply_syncs_companion_only() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(&flock_home).unwrap();

    let token = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    fs::write(flock_home.join("auth.token"), format!("{token}\n")).unwrap();

    // .claude.json already has mcpServers.flock with current token, but settings.json does NOT exist
    let claude_json_bytes = build_patched_json_bytes(
        b"{}\n",
        &["mcpServers", "flock"],
        serde_json::json!({
            "type": "http",
            "url": format!("http://127.0.0.1:47200/mcp?peer=claude&token={token}"),
        }),
    )
    .unwrap();
    fs::write(home.join(".claude.json"), &claude_json_bytes).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home,
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    // Detect must mark applied=false + mcp_permissions_missing=true
    let det_before = detect_with_paths(&paths)
        .unwrap()
        .into_iter()
        .find(|d| d.id == "claude")
        .unwrap();
    assert!(!det_before.applied);
    assert!(det_before.details.contains("mcp_permissions_missing=true"));

    // Doctor must fail claude_config with permissions_allowed=false and actionable hint
    let doc_before = doctor_with_paths(&paths).unwrap();
    let claude_check_before = doc_before
        .checks
        .iter()
        .find(|c| c.name == "claude_config")
        .unwrap();
    assert!(!claude_check_before.ok);
    assert!(claude_check_before.message.contains("permissions_allowed=false"));
    assert!(claude_check_before.message.contains("flock apply claude"));

    // Apply claude must STILL run and create settings.json even though .claude.json was up to date
    let applied = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(applied.changed);
    assert_eq!(fs::read(home.join(".claude.json")).unwrap(), claude_json_bytes);
    let settings_path = paths.claude_settings_path();
    assert!(settings_path.is_file());
    assert!(json_array_contains_all(
        &fs::read(&settings_path).unwrap(),
        &["permissions", "allow"],
        CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES
    ));

    let det_after = detect_with_paths(&paths)
        .unwrap()
        .into_iter()
        .find(|d| d.id == "claude")
        .unwrap();
    assert!(det_after.applied);

    let doc_after = doctor_with_paths(&paths).unwrap();
    let claude_check_after = doc_after
        .checks
        .iter()
        .find(|c| c.name == "claude_config")
        .unwrap();
    assert!(claude_check_after.ok);
    assert!(claude_check_after.message.contains("permissions_allowed=true"));

    // Rollback deletes newly created settings.json since !existed_before and resulting object is empty,
    // and strips mcpServers.flock from .claude.json while preserving pre-existing mcpServers container
    let rb = rollback_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap();
    assert!(rb.changed);
    assert!(!settings_path.exists());
    let claude_after_rb: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(claude_after_rb, serde_json::json!({ "mcpServers": {} }));
}

#[test]
fn claude_apply_rejects_malformed_permissions_container_without_mutating_disk() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let repo = tmp.path().join("repo");
    setup_sandbox_repo(&repo, true);
    fs::create_dir_all(home.join(".claude")).unwrap();

    fs::write(home.join(".claude.json"), "{}\n").unwrap();
    let bad_settings = br#"{"permissions":{"allow":"not-an-array"}}"#;
    let settings_path = home.join(".claude").join("settings.json");
    fs::write(&settings_path, bad_settings).unwrap();

    let paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home,
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        repo,
    );

    let err = apply_with_paths(&paths, HarnessTarget::ClaudeCode, false).unwrap_err();
    assert!(err.to_string().contains("not an array"));
    assert_eq!(fs::read(&settings_path).unwrap(), bad_settings);
    assert_eq!(fs::read_to_string(home.join(".claude.json")).unwrap(), "{}\n");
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
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".config").join("opencode")).unwrap();
    fs::create_dir_all(home.join(".gemini")).unwrap();

    fs::write(home.join(".claude.json"), "{\"userKey\":1}\n").unwrap();
    fs::write(home.join(".codex").join("config.toml"), "model = \"gpt-5\"\n").unwrap();
    fs::write(
        home.join(".config").join("opencode").join("opencode.json"),
        "{\"theme\":\"dark\"}\n",
    )
    .unwrap();
    fs::write(home.join(".gemini").join("settings.json"), "{\"vim\":true}\n").unwrap();

    let paths = InstallerPaths::for_sandbox(home, flock_home, dsh_home, gemini_home, repo);

    for target in [
        HarnessTarget::Antigravity,
        HarnessTarget::DshDesktop,
        HarnessTarget::ClaudeCode,
        HarnessTarget::Codex,
        HarnessTarget::OpenCode,
        HarnessTarget::GeminiCli,
    ] {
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
    assert!(agy_dry.diff_preview.contains("peer=antigravity"));

    let dsh_dry = apply_with_paths(&paths, HarnessTarget::DshDesktop, true).unwrap();
    assert!(dsh_dry.diff_preview.contains(FLOCK_BLOCK_START));
    assert!(dsh_dry.diff_preview.contains("dsh-plugin-flock"));

    let claude_dry = apply_with_paths(&paths, HarnessTarget::ClaudeCode, true).unwrap();
    assert!(claude_dry.diff_preview.contains("mcpServers"));
    assert!(claude_dry.diff_preview.contains("mcp__flock__flock_roster"));
    assert!(!claude_dry.diff_preview.contains("userKey"));

    let codex_dry = apply_with_paths(&paths, HarnessTarget::Codex, true).unwrap();
    assert!(codex_dry.diff_preview.contains("[mcp_servers.flock]"));
    assert!(!codex_dry.diff_preview.contains("gpt-5"));

    let oc_dry = apply_with_paths(&paths, HarnessTarget::OpenCode, true).unwrap();
    assert!(oc_dry.diff_preview.contains("\"mcp\""));
    assert!(!oc_dry.diff_preview.contains("theme"));

    let gem_dry = apply_with_paths(&paths, HarnessTarget::GeminiCli, true).unwrap();
    assert!(gem_dry.diff_preview.contains("httpUrl"));
    assert!(!gem_dry.diff_preview.contains("vim"));
}
