use flock_assets::paths::McpConfigFormat;
use flock_assets::{
    AdoptMcpRequest, AdoptSkillRequest, AssetPaths, HarnessAssetProvider, ManagedMcpServer,
    McpScanTarget, McpTransport, RollbackMcpRequest, RollbackSkillRequest, SkillScanTarget,
    add_custom_source, adopt_mcp, adopt_skill, create_or_update_skill, delete_managed_mcp,
    import_skill_from_path, list_external_sources, load_mcp_cache, load_mcp_library,
    load_skill_library, read_skill_content, remove_custom_source, rollback_mcp, rollback_skill,
    scan_unmanaged_mcps, scan_unmanaged_skills, set_mcp_peers, set_skill_peers,
    upsert_managed_mcp,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    paths: AssetPaths,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let flock_home = home.join(".config").join("flock");
        let dsh_home = home.join(".dsh");
        let gemini_home = home.join(".gemini");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();
        fs::create_dir_all(&dsh_home).unwrap();
        fs::create_dir_all(&gemini_home).unwrap();
        fs::create_dir_all(&repo_root).unwrap();

        let paths = AssetPaths::for_sandbox(home, flock_home, dsh_home, gemini_home, repo_root);
        Self { _tmp: tmp, paths }
    }
}

fn seed_mcp_config(sb: &Sandbox, config: serde_json::Value) -> PathBuf {
    let file = sb
        .paths
        .installer
        .gemini_home
        .join("antigravity/mcp_config.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, serde_json::to_vec(&config).unwrap()).unwrap();
    file
}

fn adopt_request(id: &str, dry_run: bool) -> AdoptMcpRequest {
    AdoptMcpRequest {
        server_id: id.into(),
        source_harness: "antigravity".into(),
        source_config_path: None,
        enabled_peers: BTreeSet::new(),
        take_over_harnesses: vec!["antigravity".into()],
        dry_run,
    }
}

#[test]
fn mcp_adoption_results_hide_transport_values_in_every_action() {
    let sb = Sandbox::new();
    let secret = format!("SYNTHETIC_MARKER{}", "x".repeat(100_000));
    let config = serde_json::json!({"mcpServers": {
        "stdio": {"command":"SYNTHETIC_COMMAND","args":["--key",secret],"env":{"TOKEN":"SYNTHETIC_ENV"}},
        "http": {"url":format!("https://example.invalid/{}?other=SYNTHETIC_QUERY", secret),
                 "headers":{"Authorization":"SYNTHETIC_HEADER"}},
        "sse": {"type":"sse","url":"https://example.invalid/SYNTHETIC_PATH?token=SYNTHETIC_TOKEN"}
    }});
    let file = seed_mcp_config(&sb, config.clone());
    for id in ["stdio", "http", "sse"] {
        let before = fs::read(&file).unwrap();
        for dry_run in [true, false] {
            let result = adopt_mcp(&sb.paths, adopt_request(id, dry_run)).unwrap();
            let output = serde_json::to_string(&result).unwrap();
            assert!(!output.contains("SYNTHETIC"), "leaked {id} configuration");
            assert!(!output.contains("example.invalid"));
            assert!(output.len() < 2048);
            assert!(result.actions[0].summary.contains(&format!("[{id}]")));
            assert!(
                result.actions[1]
                    .diff_preview
                    .contains(&format!("-MCP {id}"))
            );
            if dry_run {
                assert_eq!(fs::read(&file).unwrap(), before);
            }
        }
    }
    let restored = rollback_mcp(&sb.paths, RollbackMcpRequest::default()).unwrap();
    assert!(
        !serde_json::to_string(&restored)
            .unwrap()
            .contains("SYNTHETIC")
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(file).unwrap()).unwrap(),
        config
    );
}

#[test]
fn mcp_batch_rollback_restores_every_entry_in_one_file_and_is_retryable() {
    let sb = Sandbox::new();
    let mut config = serde_json::json!({"unrelated":42, "mcpServers": {
        "alpha":{"command":"test-a"}, "beta":{"command":"test-b"}, "other":{"command":"keep"}
    }});
    let file = seed_mcp_config(&sb, config.clone());
    for id in ["alpha", "beta"] {
        adopt_mcp(&sb.paths, adopt_request(id, false)).unwrap();
    }

    let mut current = config.clone();
    current["unrelated"] = serde_json::json!(43);
    config["unrelated"] = current["unrelated"].clone();
    for id in ["alpha", "beta"] {
        current["mcpServers"].as_object_mut().unwrap().remove(id);
    }
    let before = serde_json::to_vec(&current).unwrap();
    fs::write(&file, &before).unwrap();
    let preview = || {
        rollback_mcp(
            &sb.paths,
            RollbackMcpRequest {
                dry_run: true,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let dry = preview();
    assert_eq!(dry.actions.len(), 2);
    assert_eq!(fs::read(&file).unwrap(), before);

    // A directory at the destination reliably makes atomic rename fail, even as root.
    let stash = fs::read(sb.paths.assets_stash_path()).unwrap();
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert!(rollback_mcp(&sb.paths, RollbackMcpRequest::default()).is_err());
    assert_eq!(fs::read(sb.paths.assets_stash_path()).unwrap(), stash);
    fs::remove_dir(&file).unwrap();
    fs::write(&file, before).unwrap();

    let result = rollback_mcp(&sb.paths, RollbackMcpRequest::default()).unwrap();
    assert_eq!(
        serde_json::to_value(result.actions).unwrap(),
        serde_json::to_value(dry.actions).unwrap()
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(file).unwrap()).unwrap(),
        config
    );
    assert!(preview().actions.is_empty());
    let lib = load_mcp_library(&sb.paths).unwrap();
    for id in ["alpha", "beta"] {
        assert!(!lib.servers[id].enabled_peers.contains("antigravity"));
    }
}

#[test]
fn mcp_rollback_preview_distinguishes_add_overwrite_and_unchanged() {
    let sb = Sandbox::new();
    let original = serde_json::json!({"mcpServers": {
        "sample": {"command": "SYNTHETIC_ORIG", "args": ["orig-arg"]}
    }});
    let file = seed_mcp_config(&sb, original.clone());
    adopt_mcp(&sb.paths, adopt_request("sample", false)).unwrap();

    // Case 1: Entry absent -> +MCP add preview.
    let dry_add = rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            dry_run: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry_add.actions[0].diff_preview.contains("+MCP sample"));
    assert!(!dry_add.actions[0].summary.contains("overwrites existing"));

    // Case 2: User recreated same-named MCP with different config -> ~MCP overwrite preview.
    let user_edit = serde_json::json!({"mcpServers": {
        "sample": {"command": "SYNTHETIC_USER_NEW", "args": ["user-arg"]}
    }});
    fs::write(&file, serde_json::to_vec(&user_edit).unwrap()).unwrap();
    let dry_overwrite = rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            dry_run: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        dry_overwrite.actions[0]
            .diff_preview
            .contains("~MCP sample (overwrite existing")
    );
    assert!(
        dry_overwrite.actions[0]
            .summary
            .contains("overwrites existing")
    );
    assert!(!dry_overwrite.actions[0].diff_preview.contains("SYNTHETIC"));

    // Case 3: User recreated same-named MCP with identical config -> unchanged preview.
    let mut with_nl = serde_json::to_vec_pretty(&original).unwrap();
    with_nl.push(b'\n');
    fs::write(&file, &with_nl).unwrap();
    let dry_same_exact = rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            dry_run: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(dry_same_exact.actions[0].diff_preview.is_empty());
    assert!(dry_same_exact.actions[0].summary.contains("already matches"));

    // Real rollback on overwrite restores original entry and reports overwrite.
    fs::write(&file, serde_json::to_vec(&user_edit).unwrap()).unwrap();
    let applied = rollback_mcp(&sb.paths, RollbackMcpRequest::default()).unwrap();
    assert!(
        applied.actions[0]
            .diff_preview
            .contains("~MCP sample (overwrite existing")
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&file).unwrap()).unwrap(),
        original
    );
}

#[test]
fn mcp_scan_conflict_adopt_zero_interference_and_exact_rollback() {
    let sb = Sandbox::new();

    // Seed Antigravity ~/.gemini/antigravity/mcp_config.json with unrelated keys + flock (locked) + chrome-devtools
    let agy_cfg = sb
        .paths
        .installer
        .gemini_home
        .join("antigravity")
        .join("mcp_config.json");
    fs::create_dir_all(agy_cfg.parent().unwrap()).unwrap();
    fs::write(
        &agy_cfg,
        r#"{
  "userModel": "gemini",
  "numStartups": 42,
  "mcpServers": {
    "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=antigravity&token=secret-flock-tok" },
    "chrome-devtools": {
      "command": "npx",
      "args": ["-y", "chrome-devtools-mcp@latest"],
      "env": { "API_TOKEN": "tok-agy-123" }
    }
  }
}
"#,
    )
    .unwrap();

    // Seed custom TOML source with comments + model + flock + conflicting chrome-devtools (exercises TOML zero-interference)
    let toml_cfg = sb._tmp.path().join("custom-tool").join("config.toml");
    fs::create_dir_all(toml_cfg.parent().unwrap()).unwrap();
    fs::write(
        &toml_cfg,
        r#"# User comment preserved
model = "custom-v1"

[mcp_servers.flock]
url = "http://127.0.0.1:47200/mcp?peer=antigravity&token=secret-flock-tok"

[mcp_servers.chrome-devtools]
command = "npx"
args = ["-y", "chrome-devtools-mcp@0.9.0"]

[mcp_servers.chrome-devtools.env]
API_TOKEN = "tok-toml-999"
"#,
    )
    .unwrap();
    let custom_toml = add_custom_source(
        &sb.paths,
        "mcp",
        "Custom TOML",
        &toml_cfg.display().to_string(),
    )
    .unwrap();
    let custom_toml_harness = format!("custom:{}", custom_toml.id);

    // Seed DSH ~/.dsh/mcp.json
    let dsh_cfg = sb.paths.installer.dsh_home.join("mcp.json");
    fs::create_dir_all(dsh_cfg.parent().unwrap()).unwrap();
    fs::write(
        &dsh_cfg,
        r#"{
  "$schema": "https://dsh.local/mcp.json",
  "mcpServers": {
    "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=dsh&token=secret-flock-tok" },
    "chrome-devtools": {
      "command": "npx",
      "args": ["-y", "chrome-devtools-mcp@latest"],
      "env": { "API_TOKEN": "tok-dsh-777" }
    }
  }
}
"#,
    )
    .unwrap();

    // Seed Antigravity config.json (Zero-Interference: must NEVER be scanned/touched)
    let agy_forbidden = sb.paths.installer.gemini_home.join("config").join("config.json");
    fs::create_dir_all(agy_forbidden.parent().unwrap()).unwrap();
    fs::write(&agy_forbidden, r#"{"secret":"untouched"}"#).unwrap();

    // 1. Scan discovers chrome-devtools (conflict between TOML and antigravity) and locked flock without false conflict
    let groups = scan_unmanaged_mcps(&sb.paths).unwrap();
    let flock_group = groups.iter().find(|g| g.id == "flock").unwrap();
    assert!(flock_group.locked);
    assert!(!flock_group.has_conflict);
    assert!(flock_group.diff_summary.is_empty());
    assert!(flock_group.instances.iter().all(|i| {
        let sum = i.transport.summary();
        !sum.contains("secret-flock-tok")
            && !i.raw_summary.contains("secret-flock-tok")
            && sum.contains("token=••••••••")
    }));

    let cdt_group = groups.iter().find(|g| g.id == "chrome-devtools").unwrap();
    assert!(!cdt_group.locked);
    assert!(cdt_group.has_conflict);
    assert_eq!(cdt_group.instances.len(), 3);
    // Secret masked in scan output
    assert!(
        cdt_group.instances.iter().all(|i| match &i.transport {
            McpTransport::Stdio { env, .. } => env.get("API_TOKEN").unwrap() == "••••••••",
            _ => false,
        })
    );

    // 2. Reject adopting locked `flock`
    assert!(
        adopt_mcp(
            &sb.paths,
            AdoptMcpRequest {
                server_id: "flock".into(),
                source_harness: "antigravity".into(),
                source_config_path: None,
                enabled_peers: BTreeSet::new(),
                take_over_harnesses: Vec::new(),
                dry_run: false,
            }
        )
        .is_err()
    );

    // 3. Dry-run adopt chrome-devtools from antigravity leaves all files untouched
    let dry = adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "chrome-devtools".into(),
            source_harness: "antigravity".into(),
            source_config_path: None,
            enabled_peers: ["antigravity", "dsh"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            take_over_harnesses: Vec::new(),
            dry_run: true,
        },
    )
    .unwrap();
    assert!(dry.dry_run);
    assert_eq!(dry.actions.len(), 4); // 1 import + 3 takeover removals
    for action in &dry.actions[1..] {
        assert!(action.diff_preview.contains("-MCP chrome-devtools"));
        assert!(!action.diff_preview.contains("tok-"));
        assert!(!action.diff_preview.contains("secret-flock-tok"));
        assert!(!action.diff_preview.contains("API_TOKEN"));
    }
    assert!(fs::read_to_string(&agy_cfg).unwrap().contains("chrome-devtools"));

    // 4. Real adopt removes direct entries and preserves unrelated keys & comments
    let res = adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "chrome-devtools".into(),
            source_harness: "antigravity".into(),
            source_config_path: None,
            enabled_peers: ["antigravity", "dsh"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!res.dry_run);

    let agy_after = fs::read_to_string(&agy_cfg).unwrap();
    assert!(!agy_after.contains("chrome-devtools"));
    assert!(agy_after.contains(r#""userModel": "gemini""#));
    assert!(agy_after.contains(r#""flock""#));

    let toml_after = fs::read_to_string(&toml_cfg).unwrap();
    assert!(!toml_after.contains("chrome-devtools"));
    assert!(toml_after.contains("# User comment preserved"));
    assert!(toml_after.contains(r#"model = "custom-v1""#));

    let dsh_after = fs::read_to_string(&dsh_cfg).unwrap();
    assert!(!dsh_after.contains("chrome-devtools"));
    assert!(dsh_after.contains(r#""$schema""#));

    let lib = load_mcp_library(&sb.paths).unwrap();
    let srv = lib.servers.get("chrome-devtools").unwrap();
    match &srv.transport {
        McpTransport::Stdio { env, .. } => {
            // Canonical stored real unmasked secret from chosen source (antigravity)
            assert_eq!(env.get("API_TOKEN").unwrap(), "tok-agy-123");
        }
        _ => panic!("expected stdio"),
    }

    // 5. Partial rollback for custom TOML restores exact original TOML entry & comments
    let rb_toml = rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            server_id: Some("chrome-devtools".into()),
            harness: Some(custom_toml_harness),
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(rb_toml.actions.len(), 1);
    assert!(rb_toml.actions[0].diff_preview.contains("+MCP chrome-devtools"));
    assert!(!rb_toml.actions[0].diff_preview.contains("tok-toml-999"));
    let toml_restored = fs::read_to_string(&toml_cfg).unwrap();
    assert!(toml_restored.contains("chrome-devtools-mcp@0.9.0"));
    assert!(toml_restored.contains("tok-toml-999"));
    assert!(toml_restored.contains("# User comment preserved"));
    let lib_after_toml_rb = load_mcp_library(&sb.paths).unwrap();
    assert!(
        lib_after_toml_rb
            .servers
            .get("chrome-devtools")
            .unwrap()
            .enabled_peers
            .contains("antigravity")
    );

    // 6. Global rollback restores remaining antigravity & dsh entries
    let rb_all = rollback_mcp(&sb.paths, RollbackMcpRequest::default()).unwrap();
    assert_eq!(rb_all.actions.len(), 2);
    assert!(fs::read_to_string(&agy_cfg).unwrap().contains("tok-agy-123"));
    assert!(fs::read_to_string(&dsh_cfg).unwrap().contains("tok-dsh-777"));
    assert_eq!(
        fs::read_to_string(&agy_forbidden).unwrap(),
        r#"{"secret":"untouched"}"#
    );
}

#[test]
fn upsert_preserves_masked_secrets() {
    let sb = Sandbox::new();
    let mut env = BTreeMap::new();
    env.insert("SECRET_KEY".to_string(), "real-val".to_string());
    let srv = ManagedMcpServer {
        id: "demo".into(),
        scope: Default::default(),
        description: None,
        transport: McpTransport::Stdio {
            command: "node".into(),
            args: vec!["index.js".into()],
            env,
            cwd: None,
        },
        enabled_peers: ["antigravity".to_string()].into_iter().collect(),
        keep_alive: false,
        idle_timeout_secs: 600,
        call_timeout_secs: 60,
        created_at: 0,
        updated_at: 0,
    };
    upsert_managed_mcp(&sb.paths, srv).unwrap();

    // Update from UI with masked secret placeholder should retain "real-val"
    let mut masked_env = BTreeMap::new();
    masked_env.insert("SECRET_KEY".to_string(), flock_assets::MASKED_SECRET.to_string());
    let updated = upsert_managed_mcp(
        &sb.paths,
        ManagedMcpServer {
            id: "demo".into(),
            scope: Default::default(),
            description: Some("updated".into()),
            transport: McpTransport::Stdio {
                command: "node".into(),
                args: vec!["index.js".into()],
                env: masked_env,
                cwd: None,
            },
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            keep_alive: true,
            idle_timeout_secs: 600,
            call_timeout_secs: 60,
            created_at: 0,
            updated_at: 0,
        },
    )
    .unwrap();

    match updated.transport {
        McpTransport::Stdio { env, .. } => {
            assert_eq!(env.get("SECRET_KEY").unwrap(), "real-val");
        }
        _ => panic!("expected stdio"),
    }
}

#[test]
fn skill_scan_external_symlink_adopt_toggle_zip_import_and_rollback() {
    let sb = Sandbox::new();

    // External repo directory pointed to by Antigravity symlink (must NEVER be moved or deleted!)
    let ext_repo = sb._tmp.path().join("external-caveman-repo");
    fs::create_dir_all(&ext_repo).unwrap();
    fs::write(
        ext_repo.join("SKILL.md"),
        "---\nname: caveman\ndescription: External caveman skill\n---\n# Ext\n",
    )
    .unwrap();

    let agy_skill = sb
        .paths
        .canonical_skill_dir("antigravity")
        .unwrap()
        .join("caveman");
    fs::create_dir_all(agy_skill.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ext_repo, &agy_skill).unwrap();

    // Physical directory in DSH with different content (conflict!)
    let dsh_skill = sb.paths.canonical_skill_dir("dsh").unwrap().join("caveman");
    fs::create_dir_all(&dsh_skill).unwrap();
    fs::write(
        dsh_skill.join("SKILL.md"),
        "---\nname: caveman\ndescription: DSH local caveman\n---\n# DSH\n",
    )
    .unwrap();

    // System .system dir & empty non-skill dir in DSH (both excluded from discovery; .system remains locked against adopt)
    let dsh_sys = sb.paths.canonical_skill_dir("dsh").unwrap().join(".system");
    fs::create_dir_all(&dsh_sys).unwrap();
    let dsh_empty = sb
        .paths
        .canonical_skill_dir("dsh")
        .unwrap()
        .join("empty-runtime-dir");
    fs::create_dir_all(&dsh_empty).unwrap();

    let groups = scan_unmanaged_skills(&sb.paths).unwrap();
    assert!(!groups.iter().any(|g| g.id == ".system"));
    assert!(!groups.iter().any(|g| g.id == "empty-runtime-dir"));
    assert!(
        adopt_skill(
            &sb.paths,
            AdoptSkillRequest {
                skill_id: ".system".into(),
                source_harness: "dsh".into(),
                source_target_path: None,
                enabled_peers: BTreeSet::new(),
                take_over_harnesses: Vec::new(),
                dry_run: false,
            }
        )
        .is_err()
    );
    let caveman = groups.iter().find(|g| g.id == "caveman").unwrap();
    assert!(caveman.has_conflict);
    assert_eq!(caveman.instances.len(), 2);

    // Adopt caveman choosing antigravity as source of truth, enabling antigravity + dsh
    let enabled: BTreeSet<String> = ["antigravity", "dsh"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let res = adopt_skill(
        &sb.paths,
        AdoptSkillRequest {
            skill_id: "caveman".into(),
            source_harness: "antigravity".into(),
            source_target_path: None,
            enabled_peers: enabled,
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!res.dry_run);

    // External repo must still exist untouched!
    assert!(ext_repo.join("SKILL.md").is_file());
    assert!(
        read_skill_content(&sb.paths, "caveman")
            .unwrap()
            .contains("External caveman skill")
    );

    // Antigravity and DSH now link to Flock's canonical dir
    assert!(fs::read_link(&agy_skill).unwrap().ends_with("skills/caveman"));
    assert!(fs::read_link(&dsh_skill).unwrap().ends_with("skills/caveman"));

    // Toggle peers: turn off dsh, keep antigravity
    let toggled = set_skill_peers(
        &sb.paths,
        "caveman",
        ["antigravity"].into_iter().map(str::to_string).collect(),
    )
    .unwrap();
    assert!(toggled.enabled_peers.contains("antigravity"));
    assert!(!dsh_skill.exists());
    assert!(agy_skill.exists());

    // Rollback caveman restores DSH's original physical content AND Antigravity's original external symlink
    let rb = rollback_skill(&sb.paths, RollbackSkillRequest::default()).unwrap();
    assert_eq!(rb.actions.len(), 2);
    assert!(
        fs::read_to_string(dsh_skill.join("SKILL.md"))
            .unwrap()
            .contains("DSH local caveman")
    );
    assert_eq!(fs::read_link(&agy_skill).unwrap(), ext_repo);

    // Zip import test (and zip-slip rejection)
    let good_zip = sb._tmp.path().join("my-zip-skill.zip");
    {
        let f = fs::File::create(&good_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("my-zip-skill/SKILL.md", opts).unwrap();
        zw.write_all(b"---\nname: zip-skill\ndescription: From zip\n---\nBody\n")
            .unwrap();
        zw.finish().unwrap();
    }
    let imported = import_skill_from_path(
        &sb.paths,
        &good_zip,
        None,
        ["dsh".to_string()].into_iter().collect(),
    )
    .unwrap();
    assert_eq!(imported.id, "my-zip-skill");
    assert_eq!(imported.description, "From zip");
    assert!(
        sb.paths
            .canonical_skill_dir("dsh")
            .unwrap()
            .join("my-zip-skill")
            .join("SKILL.md")
            .is_file()
    );

    // Create custom skill
    let custom = create_or_update_skill(
        &sb.paths,
        "custom-test",
        "---\nname: Custom Test\ndescription: Hello\n---\n# Hi\n",
        ["antigravity".to_string()].into_iter().collect(),
    )
    .unwrap();
    assert_eq!(custom.name, "Custom Test");
    assert!(load_skill_library(&sb.paths).unwrap().skills.contains_key("custom-test"));
}

#[test]
fn antigravity_migrated_settings_skill_adopt_toggle_and_rollback() {
    let sb = Sandbox::new();
    let migrated_skill = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("plugins")
        .join("migrated-settings")
        .join("skills")
        .join("huashu-design");
    fs::create_dir_all(&migrated_skill).unwrap();
    fs::write(
        migrated_skill.join("SKILL.md"),
        "---\nname: huashu-design\ndescription: Migrated skill\n---\n# Huashu\n",
    )
    .unwrap();

    // 1. Scan marks migrated-settings skill as takeover_supported = true
    let groups = scan_unmanaged_skills(&sb.paths).unwrap();
    let group = groups.iter().find(|g| g.id == "huashu-design").unwrap();
    assert_eq!(group.instances.len(), 1);
    assert!(group.instances[0].takeover_supported);

    // 2. Adopt removes migrated-settings copy into backup & links ~/.gemini/config/skills/huashu-design
    let res = adopt_skill(
        &sb.paths,
        AdoptSkillRequest {
            skill_id: "huashu-design".into(),
            source_harness: "antigravity".into(),
            source_target_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: vec!["antigravity".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!res.dry_run);
    assert!(!migrated_skill.exists());
    let canon_link = sb
        .paths
        .canonical_skill_dir("antigravity")
        .unwrap()
        .join("huashu-design");
    assert!(
        fs::read_link(&canon_link)
            .unwrap()
            .ends_with("skills/huashu-design")
    );

    // 3. Disabling antigravity removes canonical symlink cleanly with no residual in migrated-settings
    let toggled = set_skill_peers(&sb.paths, "huashu-design", BTreeSet::new()).unwrap();
    assert!(toggled.enabled_peers.is_empty());
    assert!(!canon_link.exists());
    assert!(!migrated_skill.exists());

    // 4. Re-enable antigravity then rollback removes canonical symlink & restores migrated-settings verbatim
    set_skill_peers(
        &sb.paths,
        "huashu-design",
        ["antigravity".to_string()].into_iter().collect(),
    )
    .unwrap();
    assert!(canon_link.exists());

    let rb = rollback_skill(
        &sb.paths,
        RollbackSkillRequest {
            skill_id: Some("huashu-design".into()),
            harness: Some("antigravity".into()),
            source_target_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(rb.actions.len(), 1);
    assert!(!canon_link.exists());
    assert!(
        fs::read_to_string(migrated_skill.join("SKILL.md"))
            .unwrap()
            .contains("Migrated skill")
    );
}

#[test]
fn universal_external_discovery_takeover_and_exact_rollback() {
    let sb = Sandbox::new();
    let home = &sb.paths.installer.home_dir;

    // 1. Cursor mcp.json + generic array-based library (e.g. ~/.config/magpie/library.json)
    let cursor_mcp = home.join(".cursor").join("mcp.json");
    fs::create_dir_all(cursor_mcp.parent().unwrap()).unwrap();
    fs::write(
        &cursor_mcp,
        r#"{"mcpServers":{"cursor-only":{"command":"npx","args":["-y","foo"]}}}"#,
    )
    .unwrap();

    let magpie_lib = home.join(".config").join("magpie").join("library.json");
    fs::create_dir_all(magpie_lib.parent().unwrap()).unwrap();
    let magpie_raw = r#"{
  "mcp": [
    { "name": "ext-stdio", "transport": "stdio", "command": "uvx", "args": ["demo"], "env": { "SECRET_TOKEN": "s1" } },
    { "name": "ext-http", "url": "http://127.0.0.1:9999/mcp" }
  ],
  "keepMe": true
}"#;
    fs::write(&magpie_lib, magpie_raw).unwrap();

    let mcps = scan_unmanaged_mcps(&sb.paths).unwrap();
    let c_only = mcps.iter().find(|g| g.id == "cursor-only").unwrap();
    assert_eq!(c_only.instances[0].harness, "external:cursor");
    assert!(c_only.instances[0].takeover_supported);

    let ext_stdio = mcps.iter().find(|g| g.id == "ext-stdio").unwrap();
    assert_eq!(ext_stdio.instances[0].harness, "external:magpie");
    assert!(ext_stdio.instances[0].takeover_supported);
    assert!(mcps.iter().any(|g| g.id == "ext-http"));

    // Adopt ext-stdio and take over external:magpie -> removes array element cleanly & rolls back verbatim
    let res = adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "ext-stdio".into(),
            source_harness: "external:magpie".into(),
            source_config_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: vec!["external:magpie".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!res.dry_run);
    let magpie_after = fs::read_to_string(&magpie_lib).unwrap();
    assert!(!magpie_after.contains("ext-stdio"));
    assert!(magpie_after.contains("ext-http"));
    assert!(magpie_after.contains("\"keepMe\": true"));
    assert!(load_mcp_library(&sb.paths).unwrap().servers.contains_key("ext-stdio"));
    let mcps_after = scan_unmanaged_mcps(&sb.paths).unwrap();
    assert!(!mcps_after.iter().any(|g| g.id == "ext-stdio"));

    rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            server_id: Some("ext-stdio".into()),
            harness: Some("external:magpie".into()),
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    let magpie_restored = fs::read_to_string(&magpie_lib).unwrap();
    assert!(magpie_restored.contains("ext-stdio"));
    assert!(magpie_restored.contains("\"SECRET_TOKEN\": \"s1\""));

    // Adopt cursor-only from external:cursor + exact rollback
    adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "cursor-only".into(),
            source_harness: "external:cursor".into(),
            source_config_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: vec!["external:cursor".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!fs::read_to_string(&cursor_mcp).unwrap().contains("cursor-only"));
    rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            server_id: Some("cursor-only".into()),
            harness: Some("external:cursor".into()),
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(fs::read_to_string(&cursor_mcp).unwrap().contains("cursor-only"));

    // 2. Vendor-agnostic external symlink library inference discovers unlinked sibling & supports full takeover/rollback
    let ext_lib = sb._tmp.path().join("third-party-skills");
    fs::create_dir_all(ext_lib.join("linked-one")).unwrap();
    fs::write(
        ext_lib.join("linked-one").join("SKILL.md"),
        "---\nname: linked-one\ndescription: Linked\n---\n",
    )
    .unwrap();
    fs::create_dir_all(ext_lib.join("unlinked-sibling")).unwrap();
    fs::write(
        ext_lib.join("unlinked-sibling").join("SKILL.md"),
        "---\nname: unlinked-sibling\ndescription: Sibling\n---\n",
    )
    .unwrap();

    let dsh_linked = sb.paths.canonical_skill_dir("dsh").unwrap().join("linked-one");
    fs::create_dir_all(dsh_linked.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(ext_lib.join("linked-one"), &dsh_linked).unwrap();

    let skills = scan_unmanaged_skills(&sb.paths).unwrap();
    let linked_group = skills.iter().find(|g| g.id == "linked-one").unwrap();
    assert!(linked_group.instances.iter().any(|i| i.harness == "dsh" && i.takeover_supported));
    assert!(
        linked_group
            .instances
            .iter()
            .any(|i| i.harness == "external:linked-lib" && i.takeover_supported)
    );

    // Adopt linked-one taking over both dsh symlink and external:linked-lib physical dir, then rollback both
    adopt_skill(
        &sb.paths,
        AdoptSkillRequest {
            skill_id: "linked-one".into(),
            source_harness: "external:linked-lib".into(),
            source_target_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!dsh_linked.exists());
    assert!(!ext_lib.join("linked-one").exists());

    rollback_skill(
        &sb.paths,
        RollbackSkillRequest {
            skill_id: Some("linked-one".into()),
            harness: None,
            source_target_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(ext_lib.join("linked-one").join("SKILL.md").is_file());
    assert!(fs::symlink_metadata(&dsh_linked).is_ok());

    let sibling_group = skills.iter().find(|g| g.id == "unlinked-sibling").unwrap();
    assert_eq!(sibling_group.instances[0].harness, "external:linked-lib");
    assert!(sibling_group.instances[0].takeover_supported);

    adopt_skill(
        &sb.paths,
        AdoptSkillRequest {
            skill_id: "unlinked-sibling".into(),
            source_harness: "external:linked-lib".into(),
            source_target_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(
        !scan_unmanaged_skills(&sb.paths)
            .unwrap()
            .iter()
            .any(|g| g.id == "unlinked-sibling")
    );

    // 3. Custom scan source add/list/scan/takeover/rollback/remove
    let custom_mcp_file = sb._tmp.path().join("custom-tool-mcp.json");
    fs::write(
        &custom_mcp_file,
        r#"{"servers":{"custom-srv":{"url":"http://127.0.0.1:5555/mcp"}}}"#,
    )
    .unwrap();
    let added = add_custom_source(
        &sb.paths,
        "mcp",
        "My Custom Tool",
        &custom_mcp_file.display().to_string(),
    )
    .unwrap();
    let listed = list_external_sources(&sb.paths).unwrap();
    assert!(listed.iter().any(|s| s.custom && s.id == added.id));
    let mcps_with_custom = scan_unmanaged_mcps(&sb.paths).unwrap();
    assert!(mcps_with_custom.iter().any(|g| g.id == "custom-srv"));

    adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "custom-srv".into(),
            source_harness: format!("custom:{}", added.id),
            source_config_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!fs::read_to_string(&custom_mcp_file).unwrap().contains("custom-srv"));
    rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            server_id: Some("custom-srv".into()),
            harness: None,
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(fs::read_to_string(&custom_mcp_file).unwrap().contains("custom-srv"));

    assert!(remove_custom_source(&sb.paths, "mcp", &added.id).unwrap());
    let mcps_without_custom = scan_unmanaged_mcps(&sb.paths).unwrap();
    assert!(!mcps_without_custom.iter().any(|g| g.id == "custom-srv"));
}

#[test]
fn linked_repo_workspace_not_inferred_as_skill_library_and_skips_heavy_dirs() {
    let sb = Sandbox::new();
    let workspace = sb._tmp.path().join("www");
    let amazing_draw = workspace.join("AmazingDraw");
    fs::create_dir_all(amazing_draw.join(".git")).unwrap();
    fs::create_dir_all(amazing_draw.join("node_modules").join("pkg")).unwrap();
    fs::write(
        amazing_draw.join("SKILL.md"),
        "---\nname: amazing-draw\ndescription: Draw\n---\n",
    )
    .unwrap();
    fs::write(amazing_draw.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(
        amazing_draw.join("node_modules").join("pkg").join("index.js"),
        "module.exports = {};\n",
    )
    .unwrap();

    fs::create_dir_all(workspace.join("other-repo-a")).unwrap();
    fs::write(workspace.join("other-repo-a").join("README.md"), "# A\n").unwrap();
    fs::create_dir_all(workspace.join("other-repo-b")).unwrap();
    fs::write(
        workspace.join("other-repo-b").join("Cargo.toml"),
        "[package]\nname = \"b\"\n",
    )
    .unwrap();

    let dsh_link = sb
        .paths
        .canonical_skill_dir("dsh")
        .unwrap()
        .join("amazing-draw");
    fs::create_dir_all(dsh_link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&amazing_draw, &dsh_link).unwrap();

    let sources = list_external_sources(&sb.paths).unwrap();
    let workspace_str = workspace.display().to_string();
    assert!(!sources.iter().any(|s| s.path == workspace_str));

    let skills = scan_unmanaged_skills(&sb.paths).unwrap();
    let found = skills.iter().find(|g| g.id == "amazing-draw").unwrap();
    assert_eq!(found.instances.len(), 1);
    assert_eq!(found.instances[0].harness, "dsh");
    assert_eq!(found.instances[0].file_count, 1);
    assert!(!skills.iter().any(|g| g.id == "other-repo-a"));
    assert!(!skills.iter().any(|g| g.id == "other-repo-b"));
}

#[test]
fn filters_host_bound_non_portable_mcps_but_keeps_portable_plugin_mcps() {
    let sb = Sandbox::new();

    // 1. Antigravity plugins: developer-knowledge requires google_credentials (filtered), gemini-api-docs is public HTTP (kept)
    let gcloud_plugin = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("plugins")
        .join("google-cloud-developer")
        .join("mcp_config.json");
    fs::create_dir_all(gcloud_plugin.parent().unwrap()).unwrap();
    fs::write(
        &gcloud_plugin,
        r#"{
  "mcpServers": {
    "developer-knowledge": {
      "serverUrl": "https://developerknowledge.googleapis.com/mcp",
      "authProviderType": "google_credentials",
      "headers": { "X-Goog-Api-Client": "plugin" }
    }
  }
}"#,
    )
    .unwrap();

    let gemini_plugin = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("plugins")
        .join("gemini-api")
        .join("mcp_config.json");
    fs::create_dir_all(gemini_plugin.parent().unwrap()).unwrap();
    fs::write(
        &gemini_plugin,
        r#"{
  "mcpServers": {
    "gemini-api-docs": {
      "serverUrl": "https://gemini-api-docs-mcp.dev"
    }
  }
}"#,
    )
    .unwrap();

    // 2. Custom TOML source: host-bound helper apps filtered; portable codegraph kept
    let custom_toml = sb._tmp.path().join("host-bound-test.toml");
    fs::write(
        &custom_toml,
        r#"[mcp_servers.computer-use]
command = "./Codex Computer Use.app/Contents/SharedSupport/SkyComputerUseClient.app/Contents/MacOS/SkyComputerUseClient"
args = ["mcp"]
cwd = "."

[mcp_servers.node_repl]
command = "/Applications/ChatGPT.app/Contents/Resources/cua_node/bin/node_repl"
args = []

[mcp_servers.node_repl.env]
SKY_CUA_SERVICE_PATH = "/tmp/Codex Computer Use.app"

[mcp_servers.grok_bundle_helper]
command = "/Applications/Grok Build.app/Contents/Resources/app/bin/grok-build"
args = ["agent"]

[mcp_servers.codegraph]
command = "codegraph"
args = ["serve", "--mcp"]
"#,
    )
    .unwrap();
    add_custom_source(
        &sb.paths,
        "mcp",
        "Host Bound TOML",
        &custom_toml.display().to_string(),
    )
    .unwrap();

    let groups = scan_unmanaged_mcps(&sb.paths).unwrap();
    assert!(groups.iter().any(|g| g.id == "gemini-api-docs"));
    assert!(groups.iter().any(|g| g.id == "codegraph"));
    assert!(!groups.iter().any(|g| g.id == "developer-knowledge"));
    assert!(!groups.iter().any(|g| g.id == "computer-use"));
    assert!(!groups.iter().any(|g| g.id == "node_repl"));
    assert!(!groups.iter().any(|g| g.id == "grok_bundle_helper"));
}

#[test]
fn add_custom_source_rejects_forbidden_antigravity_config_json() {
    let sb = Sandbox::new();
    let forbidden = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("config.json");
    fs::create_dir_all(forbidden.parent().unwrap()).unwrap();
    fs::write(&forbidden, r#"{"mcpServers":{}}"#).unwrap();

    let err = add_custom_source(
        &sb.paths,
        "mcp",
        "Forbidden Antigravity Config",
        &forbidden.display().to_string(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("forbidden config path"),
        "unexpected error: {err}"
    );
}

#[test]
fn add_custom_source_rejects_dsh_cordis_app_bundle_and_sessiongraph_redlines() {
    let sb = Sandbox::new();
    let dsh_profile = sb.paths.installer.dsh_profile_dir();
    fs::create_dir_all(&dsh_profile).unwrap();

    // 1. cordis.patch.yml
    let cordis_patch = dsh_profile.join("cordis.patch.yml");
    fs::write(&cordis_patch, "- insert: []\n").unwrap();
    let err = add_custom_source(
        &sb.paths,
        "mcp",
        "DSH Cordis Patch",
        &cordis_patch.display().to_string(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Zero-Interference redline"),
        "unexpected error: {err}"
    );

    // 2. cordis.yml
    let cordis_root = dsh_profile.join("cordis.yml");
    fs::write(&cordis_root, "[]\n").unwrap();
    let err = add_custom_source(
        &sb.paths,
        "mcp",
        "DSH Cordis Root",
        &cordis_root.display().to_string(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Zero-Interference redline"),
        "unexpected error: {err}"
    );

    // 3. Symlink to cordis.patch.yml
    #[cfg(unix)]
    {
        let sneaky_link = sb.paths.installer.home_dir.join("sneaky-mcp.json");
        std::os::unix::fs::symlink(&cordis_patch, &sneaky_link).unwrap();
        let err = add_custom_source(
            &sb.paths,
            "mcp",
            "Sneaky Cordis Link",
            &sneaky_link.display().to_string(),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("Zero-Interference redline"),
            "unexpected error: {err}"
        );
    }

    // 4. macOS .app/Contents/... (both MCP file and skill dir)
    let app_resources = sb
        .paths
        .installer
        .home_dir
        .join("DeepSeek Harness.app")
        .join("Contents")
        .join("Resources");
    fs::create_dir_all(&app_resources).unwrap();
    let app_mcp = app_resources.join("mcp.json");
    fs::write(&app_mcp, r#"{"mcpServers":{}}"#).unwrap();
    let err = add_custom_source(
        &sb.paths,
        "mcp",
        "DSH Bundle MCP",
        &app_mcp.display().to_string(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Zero-Interference redline"),
        "unexpected error: {err}"
    );
    let err = add_custom_source(
        &sb.paths,
        "skill",
        "DSH Bundle Skills",
        &app_resources.display().to_string(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Zero-Interference redline"),
        "unexpected error: {err}"
    );

    // 5. $DSH_HOME/sessiongraph/index.db
    let dsh_sg_db = sb
        .paths
        .installer
        .dsh_home
        .join("sessiongraph")
        .join("index.db");
    fs::create_dir_all(dsh_sg_db.parent().unwrap()).unwrap();
    fs::write(&dsh_sg_db, b"").unwrap();
    let err = add_custom_source(
        &sb.paths,
        "mcp",
        "DSH SessionGraph DB",
        &dsh_sg_db.display().to_string(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("Zero-Interference redline"),
        "unexpected error: {err}"
    );

    // 6. Normal custom MCP file still succeeds
    let normal_mcp = sb.paths.installer.dsh_home.join("custom-mcp.json");
    fs::write(&normal_mcp, r#"{"mcpServers":{}}"#).unwrap();
    let added = add_custom_source(
        &sb.paths,
        "mcp",
        "Custom DSH MCP",
        &normal_mcp.display().to_string(),
    )
    .unwrap();
    assert_eq!(added.id, "custom-dsh-mcp");
}

#[test]
fn multi_target_mcp_adopt_and_rollback_disambiguate_by_source_config_path() {
    let sb = Sandbox::new();

    // Two Antigravity MCP files containing conflicting definitions for the same server_id
    let agy_user_cfg = sb
        .paths
        .installer
        .gemini_home
        .join("antigravity")
        .join("mcp_config.json");
    let agy_migrated_cfg = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("plugins")
        .join("migrated-settings")
        .join("mcp_config.json");
    fs::create_dir_all(agy_user_cfg.parent().unwrap()).unwrap();
    fs::create_dir_all(agy_migrated_cfg.parent().unwrap()).unwrap();

    fs::write(
        &agy_user_cfg,
        r#"{"mcpServers":{"dual":{"command":"npx","args":["from-user-cfg"]}}}"#,
    )
    .unwrap();
    fs::write(
        &agy_migrated_cfg,
        r#"{"mcpServers":{"dual":{"command":"npx","args":["from-migrated-cfg"]}}}"#,
    )
    .unwrap();

    // Explicitly pick the migrated-settings copy via source_config_path
    adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "dual".into(),
            source_harness: "antigravity".into(),
            source_config_path: Some(agy_migrated_cfg.display().to_string()),
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();

    let lib = load_mcp_library(&sb.paths).unwrap();
    let srv = lib.servers.get("dual").unwrap();
    assert_eq!(srv.transport.summary(), "npx from-migrated-cfg");
    assert!(!fs::read_to_string(&agy_user_cfg).unwrap().contains("dual"));
    assert!(!fs::read_to_string(&agy_migrated_cfg).unwrap().contains("dual"));

    // Roll back ONLY the migrated-settings file using source_config_path
    let rb = rollback_mcp(
        &sb.paths,
        RollbackMcpRequest {
            server_id: Some("dual".into()),
            harness: Some("antigravity".into()),
            source_config_path: Some(agy_migrated_cfg.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(rb.actions.len(), 1);
    assert!(
        fs::read_to_string(&agy_migrated_cfg)
            .unwrap()
            .contains("from-migrated-cfg")
    );
    assert!(
        !fs::read_to_string(&agy_user_cfg).unwrap().contains("dual"),
        "user cfg should remain stashed when only migrated-settings was rolled back"
    );
}

#[test]
fn multi_target_skill_adopt_and_rollback_disambiguate_by_source_target_path() {
    let sb = Sandbox::new();

    let canon_skill = sb
        .paths
        .canonical_skill_dir("antigravity")
        .unwrap()
        .join("dual-skill");
    let migrated_skill = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("plugins")
        .join("migrated-settings")
        .join("skills")
        .join("dual-skill");
    fs::create_dir_all(&canon_skill).unwrap();
    fs::create_dir_all(&migrated_skill).unwrap();
    fs::write(
        canon_skill.join("SKILL.md"),
        "---\nname: dual-skill\ndescription: From canonical\n---\n# Canonical\n",
    )
    .unwrap();
    fs::write(
        migrated_skill.join("SKILL.md"),
        "---\nname: dual-skill\ndescription: From migrated\n---\n# Migrated\n",
    )
    .unwrap();

    // Explicitly adopt the migrated-settings copy via source_target_path
    adopt_skill(
        &sb.paths,
        AdoptSkillRequest {
            skill_id: "dual-skill".into(),
            source_harness: "antigravity".into(),
            source_target_path: Some(migrated_skill.display().to_string()),
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();

    assert!(
        read_skill_content(&sb.paths, "dual-skill")
            .unwrap()
            .contains("From migrated")
    );

    // Roll back ONLY the migrated-settings entry via source_target_path
    let rb = rollback_skill(
        &sb.paths,
        RollbackSkillRequest {
            skill_id: Some("dual-skill".into()),
            harness: Some("antigravity".into()),
            source_target_path: Some(migrated_skill.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(rb.actions.len(), 1);
    assert!(
        fs::read_to_string(migrated_skill.join("SKILL.md"))
            .unwrap()
            .contains("From migrated")
    );
}

#[test]
fn readonly_target_mcp_is_hidden_once_adopted_into_library() {
    use flock_assets::{HarnessAssetProvider, McpScanTarget, SkillScanTarget};
    use std::sync::Arc;

    let sb = Sandbox::new();
    let readonly_cfg = sb._tmp.path().join("readonly-provider-mcp.json");
    fs::write(
        &readonly_cfg,
        r#"{"mcpServers":{"docs-mcp":{"serverUrl":"https://docs.example.com/mcp"}}}"#,
    )
    .unwrap();

    struct ReadonlyProvider {
        cfg: PathBuf,
    }
    impl HarnessAssetProvider for ReadonlyProvider {
        fn peer_id(&self) -> &'static str {
            "antigravity"
        }
        fn mcp_targets(&self, _paths: &AssetPaths) -> Vec<McpScanTarget> {
            vec![McpScanTarget {
                harness: "antigravity".to_string(),
                config_path: self.cfg.clone(),
                format: flock_assets::paths::McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: false,
                source_note: Some("readonly provider".to_string()),
            }]
        }
        fn skill_targets(&self, _paths: &AssetPaths) -> Vec<SkillScanTarget> {
            Vec::new()
        }
        fn canonical_skill_dir(&self, _paths: &AssetPaths) -> Option<PathBuf> {
            None
        }
    }

    let paths = sb
        .paths
        .with_provider(Arc::new(ReadonlyProvider { cfg: readonly_cfg.clone() }));

    let before = scan_unmanaged_mcps(&paths).unwrap();
    let found = before.iter().find(|g| g.id == "docs-mcp").unwrap();
    assert!(!found.instances[0].takeover_supported);

    adopt_mcp(
        &paths,
        AdoptMcpRequest {
            server_id: "docs-mcp".into(),
            source_harness: "antigravity".into(),
            source_config_path: Some(readonly_cfg.display().to_string()),
            enabled_peers: ["dsh".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();

    let after = scan_unmanaged_mcps(&paths).unwrap();
    assert!(
        !after.iter().any(|g| g.id == "docs-mcp"),
        "read-only target MCP must be hidden once managed"
    );
}

#[test]
fn rollback_skill_persists_stashed_harnesses_even_when_peer_already_disabled() {
    let sb = Sandbox::new();
    let dsh_skill = sb
        .paths
        .canonical_skill_dir("dsh")
        .unwrap()
        .join("persist-test");
    fs::create_dir_all(&dsh_skill).unwrap();
    fs::write(
        dsh_skill.join("SKILL.md"),
        "---\nname: persist-test\ndescription: Test\n---\n# Test\n",
    )
    .unwrap();

    adopt_skill(
        &sb.paths,
        AdoptSkillRequest {
            skill_id: "persist-test".into(),
            source_harness: "dsh".into(),
            source_target_path: None,
            enabled_peers: ["dsh".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(
        load_skill_library(&sb.paths)
            .unwrap()
            .skills
            .get("persist-test")
            .unwrap()
            .stashed_harnesses,
        vec!["dsh".to_string()]
    );

    // Disable `dsh` BEFORE rolling back, so `enabled_peers.remove("dsh")` returns false
    set_skill_peers(&sb.paths, "persist-test", BTreeSet::new()).unwrap();

    rollback_skill(
        &sb.paths,
        RollbackSkillRequest {
            skill_id: Some("persist-test".into()),
            harness: Some("dsh".into()),
            source_target_path: None,
            dry_run: false,
        },
    )
    .unwrap();

    let reloaded = load_skill_library(&sb.paths).unwrap();
    assert!(
        reloaded
            .skills
            .get("persist-test")
            .unwrap()
            .stashed_harnesses
            .is_empty(),
        "stashed_harnesses must be persisted to skill-library.json even when peer was already disabled"
    );
}

#[test]
fn peer_validation_enforces_supported_asset_peers_strictly() {
    let sb = Sandbox::new();

    upsert_managed_mcp(
        &sb.paths,
        ManagedMcpServer {
            id: "demo-mcp".into(),
            scope: Default::default(),
            description: None,
            transport: McpTransport::Http {
                url: "http://127.0.0.1:8080/mcp".into(),
                headers: BTreeMap::new(),
            },
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            keep_alive: false,
            idle_timeout_secs: 600,
            call_timeout_secs: 60,
            created_at: 0,
            updated_at: 0,
        },
    )
    .unwrap();

    create_or_update_skill(
        &sb.paths,
        "demo-skill",
        "---\nname: demo-skill\ndescription: Demo\n---\n# Demo\n",
        ["dsh".to_string()].into_iter().collect(),
    )
    .unwrap();

    // Supported peers succeed (all 7 canonical peers)
    let all_7 = [
        "antigravity",
        "dsh",
        "chatgpt",
        "claude",
        "grok",
        "codebuddy_cn",
        "zcode",
    ];
    let updated_mcp = set_mcp_peers(
        &sb.paths,
        "demo-mcp",
        all_7.iter().map(|s| s.to_string()).collect(),
    )
    .unwrap();
    assert_eq!(
        updated_mcp.enabled_peers,
        all_7.iter().map(|s| s.to_string()).collect()
    );

    let updated_skill = set_skill_peers(
        &sb.paths,
        "demo-skill",
        all_7.iter().map(|s| s.to_string()).collect(),
    )
    .unwrap();
    assert_eq!(
        updated_skill.enabled_peers,
        all_7.iter().map(|s| s.to_string()).collect()
    );

    // Obsolete peers are ignored cleanly without failing validation
    let with_legacy_cli: BTreeSet<String> = [
        "codebuddy_cn",
        "workbuddy",
        "workbuddy_ai",
        "workbuddy_cli",
        "workbuddy_ai_cli",
        "codebuddy",
        "codebuddy_cn_cli",
        "codebuddy_cli",
        "trae",
        "trae_cn",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let updated_legacy_mcp = set_mcp_peers(&sb.paths, "demo-mcp", with_legacy_cli.clone()).unwrap();
    assert_eq!(
        updated_legacy_mcp.enabled_peers,
        ["codebuddy_cn".to_string()].into_iter().collect()
    );
    let updated_legacy_skill = set_skill_peers(&sb.paths, "demo-skill", with_legacy_cli).unwrap();
    assert_eq!(
        updated_legacy_skill.enabled_peers,
        ["codebuddy_cn".to_string()].into_iter().collect()
    );

    // Unsupported peers fail validation cleanly
    for bad_peer in ["codex", "cursor", "opencode", "gemini", "totally-unknown"] {
        assert!(
            set_mcp_peers(
                &sb.paths,
                "demo-mcp",
                [bad_peer.to_string()].into_iter().collect()
            )
            .is_err(),
            "expected MCP peer `{bad_peer}` to be rejected"
        );
        assert!(
            set_skill_peers(
                &sb.paths,
                "demo-skill",
                [bad_peer.to_string()].into_iter().collect()
            )
            .is_err(),
            "expected Skill peer `{bad_peer}` to be rejected"
        );
    }
}

#[test]
fn harness_asset_provider_overrides_targets_and_host_bound_filter() {
    let sb = Sandbox::new();
    let custom_mcp_path = sb
        .paths
        .installer
        .gemini_home
        .join("config")
        .join("mcp_config.json");
    fs::create_dir_all(custom_mcp_path.parent().unwrap()).unwrap();
    fs::write(
        &custom_mcp_path,
        r#"{
  "mcpServers": {
    "portable-one": { "command": "npx", "args": ["-y", "demo"] },
    "blocked-by-provider": { "command": "npx", "args": ["-y", "host-only"] }
  }
}"#,
    )
    .unwrap();

    let custom_skills_dir = sb._tmp.path().join("custom-agy-skills");
    fs::create_dir_all(custom_skills_dir.join("prov-skill")).unwrap();
    fs::write(
        custom_skills_dir.join("prov-skill").join("SKILL.md"),
        "---\nname: prov-skill\ndescription: Provider skill\n---\n",
    )
    .unwrap();

    struct CustomAgyProvider {
        mcp_path: PathBuf,
        skills_dir: PathBuf,
    }

    impl HarnessAssetProvider for CustomAgyProvider {
        fn peer_id(&self) -> &'static str {
            "antigravity"
        }

        fn mcp_targets(&self, _paths: &AssetPaths) -> Vec<McpScanTarget> {
            vec![McpScanTarget {
                harness: "antigravity".to_string(),
                config_path: self.mcp_path.clone(),
                format: flock_assets::paths::McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("custom provider".to_string()),
            }]
        }

        fn skill_targets(&self, _paths: &AssetPaths) -> Vec<SkillScanTarget> {
            vec![SkillScanTarget {
                harness: "antigravity".to_string(),
                skills_dir: self.skills_dir.clone(),
                takeover_supported: true,
                source_note: Some("custom provider".to_string()),
            }]
        }

        fn canonical_skill_dir(&self, _paths: &AssetPaths) -> Option<PathBuf> {
            Some(self.skills_dir.clone())
        }

        fn is_host_bound_mcp(
            &self,
            transport: &McpTransport,
            _raw_json: Option<&serde_json::Value>,
        ) -> bool {
            transport.summary().contains("host-only")
        }
    }

    let paths = sb.paths.with_provider(Arc::new(CustomAgyProvider {
        mcp_path: custom_mcp_path,
        skills_dir: custom_skills_dir.clone(),
    }));

    assert_eq!(
        paths.canonical_skill_dir("antigravity"),
        Some(custom_skills_dir)
    );

    let mcps = scan_unmanaged_mcps(&paths).unwrap();
    assert!(mcps.iter().any(|g| g.id == "portable-one"));
    assert!(!mcps.iter().any(|g| g.id == "blocked-by-provider"));

    let skills = scan_unmanaged_skills(&paths).unwrap();
    assert!(skills.iter().any(|g| g.id == "prov-skill"));
}

#[test]
fn delete_managed_mcp_auto_rolls_back_stashed_configs_and_reappears_in_scan() {
    let sb = Sandbox::new();
    let agy_cfg = sb.paths.installer.gemini_home.join("antigravity").join("mcp_config.json");
    fs::create_dir_all(agy_cfg.parent().unwrap()).unwrap();
    fs::write(
        &agy_cfg,
        r#"{
  "mcpServers": {
    "demo-mcp": {
      "command": "node",
      "args": ["/tmp/demo.js"]
    }
  }
}"#,
    )
    .unwrap();

    // 1. Adopt with takeover
    adopt_mcp(
        &sb.paths,
        AdoptMcpRequest {
            server_id: "demo-mcp".into(),
            source_harness: "antigravity".into(),
            source_config_path: None,
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            take_over_harnesses: vec!["antigravity".into()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(load_mcp_library(&sb.paths).unwrap().servers.contains_key("demo-mcp"));
    assert!(!fs::read_to_string(&agy_cfg).unwrap().contains("demo-mcp"));
    assert_eq!(
        rollback_mcp(
            &sb.paths,
            RollbackMcpRequest {
                server_id: Some("demo-mcp".into()),
                harness: None,
                source_config_path: None,
                dry_run: true,
            },
        )
        .unwrap()
        .actions
        .len(),
        1
    );
    assert!(!scan_unmanaged_mcps(&sb.paths).unwrap().iter().any(|g| g.id == "demo-mcp"));

    // 2. Delete must auto-rollback original config, clear stash, and reappear in unmanaged scan
    assert!(delete_managed_mcp(&sb.paths, "demo-mcp").unwrap());
    assert!(!load_mcp_library(&sb.paths).unwrap().servers.contains_key("demo-mcp"));
    assert!(!load_mcp_cache(&sb.paths).unwrap().servers.contains_key("demo-mcp"));
    assert!(
        rollback_mcp(
            &sb.paths,
            RollbackMcpRequest {
                server_id: Some("demo-mcp".into()),
                harness: None,
                source_config_path: None,
                dry_run: true,
            },
        )
        .unwrap()
        .actions
        .is_empty()
    );
    assert!(fs::read_to_string(&agy_cfg).unwrap().contains("demo-mcp"));
    assert!(scan_unmanaged_mcps(&sb.paths).unwrap().iter().any(|g| g.id == "demo-mcp"));

    // 3. Manually added (unstashed) MCP still deletes cleanly; deleting missing returns false
    upsert_managed_mcp(
        &sb.paths,
        ManagedMcpServer {
            id: "manual-mcp".into(),
            scope: Default::default(),
            description: None,
            transport: McpTransport::Http {
                url: "http://127.0.0.1:9999/mcp".into(),
                headers: BTreeMap::new(),
            },
            enabled_peers: ["antigravity".to_string()].into_iter().collect(),
            keep_alive: false,
            idle_timeout_secs: 600,
            call_timeout_secs: 60,
            created_at: 0,
            updated_at: 0,
        },
    )
    .unwrap();
    assert!(delete_managed_mcp(&sb.paths, "manual-mcp").unwrap());
    assert!(!delete_managed_mcp(&sb.paths, "manual-mcp").unwrap());
}

#[test]
fn claude_provider_suppresses_duplicate_external_claude_desktop_source() {
    let sb = Sandbox::new();
    let desktop_cfg = sb
        .paths
        .installer
        .home_dir
        .join("Library")
        .join("Application Support")
        .join("Claude")
        .join("claude_desktop_config.json");
    fs::create_dir_all(desktop_cfg.parent().unwrap()).unwrap();
    fs::write(
        &desktop_cfg,
        r#"{"mcpServers":{"claude-srv":{"command":"npx","args":["-y","demo"]}}}"#,
    )
    .unwrap();

    #[cfg(target_os = "macos")]
    {
        let external_before = list_external_sources(&sb.paths).unwrap();
        assert!(
            external_before
                .iter()
                .any(|s| s.id == "external:claude-desktop")
        );
    }

    struct MockClaudeProvider {
        desktop_cfg: PathBuf,
        skills_dir: PathBuf,
    }

    impl HarnessAssetProvider for MockClaudeProvider {
        fn peer_id(&self) -> &'static str {
            "claude"
        }

        fn mcp_targets(&self, _paths: &AssetPaths) -> Vec<McpScanTarget> {
            vec![McpScanTarget {
                harness: "claude".to_string(),
                config_path: self.desktop_cfg.clone(),
                format: flock_assets::paths::McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("Claude Desktop".to_string()),
            }]
        }

        fn skill_targets(&self, _paths: &AssetPaths) -> Vec<SkillScanTarget> {
            vec![SkillScanTarget {
                harness: "claude".to_string(),
                skills_dir: self.skills_dir.clone(),
                takeover_supported: true,
                source_note: None,
            }]
        }

        fn canonical_skill_dir(&self, _paths: &AssetPaths) -> Option<PathBuf> {
            Some(self.skills_dir.clone())
        }
    }

    let claude_skills = sb.paths.installer.home_dir.join(".claude").join("skills");
    let paths_with_claude = sb.paths.with_provider(Arc::new(MockClaudeProvider {
        desktop_cfg,
        skills_dir: claude_skills.clone(),
    }));

    assert_eq!(
        paths_with_claude.canonical_skill_dir("claude"),
        Some(claude_skills)
    );
    let scan_targets = paths_with_claude.mcp_scan_targets();
    assert_eq!(
        scan_targets
            .iter()
            .filter(|t| t.harness == "claude")
            .count(),
        1
    );
    assert!(
        !scan_targets
            .iter()
            .any(|t| t.harness == "external:claude-desktop")
    );
    let external_after = list_external_sources(&paths_with_claude).unwrap();
    assert!(
        !external_after
            .iter()
            .any(|s| s.id == "external:claude-desktop")
    );
}

#[test]
fn grok_provider_suppresses_duplicate_external_cursor_mcp_and_skill_sources() {
    let sb = Sandbox::new();
    let home = &sb.paths.installer.home_dir;
    let cursor_mcp = home.join(".cursor").join("mcp.json");
    let cursor_skills = home.join(".cursor").join("skills");
    fs::create_dir_all(cursor_mcp.parent().unwrap()).unwrap();
    fs::write(
        &cursor_mcp,
        r#"{"mcpServers":{"cursor-srv":{"command":"npx","args":["-y","demo"]}}}"#,
    )
    .unwrap();
    fs::create_dir_all(cursor_skills.join("cursor-skill")).unwrap();
    fs::write(
        cursor_skills.join("cursor-skill").join("SKILL.md"),
        "---\nname: cursor-skill\ndescription: Cursor skill\n---\n",
    )
    .unwrap();

    // Without a grok provider (Sandbox::new()), both MCP and skill external:cursor probes remain active
    let external_before = list_external_sources(&sb.paths).unwrap();
    assert!(
        external_before
            .iter()
            .any(|s| s.id == "external:cursor" && s.kind == "mcp")
    );
    assert!(
        external_before
            .iter()
            .any(|s| s.id == "external:cursor" && s.kind == "skill")
    );

    struct MockGrokProvider {
        mcp_path: PathBuf,
        skills_dir: PathBuf,
    }

    impl HarnessAssetProvider for MockGrokProvider {
        fn peer_id(&self) -> &'static str {
            "grok"
        }

        fn mcp_targets(&self, _paths: &AssetPaths) -> Vec<McpScanTarget> {
            vec![McpScanTarget {
                harness: "grok".to_string(),
                config_path: self.mcp_path.clone(),
                format: flock_assets::paths::McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("Grok Build".to_string()),
            }]
        }

        fn skill_targets(&self, _paths: &AssetPaths) -> Vec<SkillScanTarget> {
            vec![SkillScanTarget {
                harness: "grok".to_string(),
                skills_dir: self.skills_dir.clone(),
                takeover_supported: true,
                source_note: None,
            }]
        }

        fn canonical_skill_dir(&self, _paths: &AssetPaths) -> Option<PathBuf> {
            Some(self.skills_dir.clone())
        }
    }

    // Even when the provider uses custom paths (e.g. $CURSOR_CONFIG_DIR), external:cursor is suppressed
    let alt_mcp = sb._tmp.path().join("alt-cursor").join("mcp.json");
    let alt_skills = sb._tmp.path().join("alt-cursor").join("skills");
    fs::create_dir_all(&alt_skills).unwrap();
    fs::write(&alt_mcp, r#"{"mcpServers":{}}"#).unwrap();

    let paths_with_grok = sb.paths.with_provider(Arc::new(MockGrokProvider {
        mcp_path: alt_mcp,
        skills_dir: alt_skills.clone(),
    }));

    assert_eq!(
        paths_with_grok.canonical_skill_dir("grok"),
        Some(alt_skills)
    );
    let mcp_targets = paths_with_grok.mcp_scan_targets();
    assert_eq!(
        mcp_targets.iter().filter(|t| t.harness == "grok").count(),
        1
    );
    assert!(!mcp_targets.iter().any(|t| t.harness == "external:cursor"));

    let skill_targets = paths_with_grok.skill_scan_targets();
    assert_eq!(
        skill_targets.iter().filter(|t| t.harness == "grok").count(),
        1
    );
    assert!(!skill_targets.iter().any(|t| t.harness == "external:cursor"));

    let external_after = list_external_sources(&paths_with_grok).unwrap();
    assert!(!external_after.iter().any(|s| s.id == "external:cursor"));
}

#[test]
fn list_external_sources_dedups_native_skill_targets() {
    let sb = Sandbox::new();
    let windsurf_skills = sb.paths.installer.home_dir.join(".windsurf").join("skills");
    fs::create_dir_all(&windsurf_skills).unwrap();

    struct NativeOverlapProvider {
        skills_dir: PathBuf,
    }

    impl HarnessAssetProvider for NativeOverlapProvider {
        fn peer_id(&self) -> &'static str {
            "antigravity"
        }

        fn mcp_targets(&self, _paths: &AssetPaths) -> Vec<McpScanTarget> {
            Vec::new()
        }

        fn skill_targets(&self, _paths: &AssetPaths) -> Vec<SkillScanTarget> {
            vec![SkillScanTarget {
                harness: "antigravity".to_string(),
                skills_dir: self.skills_dir.clone(),
                takeover_supported: true,
                source_note: None,
            }]
        }

        fn canonical_skill_dir(&self, _paths: &AssetPaths) -> Option<PathBuf> {
            Some(self.skills_dir.clone())
        }
    }

    let paths_with_overlap = sb.paths.with_provider(Arc::new(NativeOverlapProvider {
        skills_dir: windsurf_skills,
    }));
    let external = list_external_sources(&paths_with_overlap).unwrap();
    assert!(!external.iter().any(|s| s.id == "external:windsurf"));
}

#[test]
fn buddy_providers_suppress_external_probes_and_dedup_canonical_paths() {
    let sb = Sandbox::new();
    let home = &sb.paths.installer.home_dir;

    let wb_mcp = home.join(".workbuddy").join("mcp.json");
    let wb_skills = home.join(".workbuddy").join("skills");
    fs::create_dir_all(wb_mcp.parent().unwrap()).unwrap();
    fs::write(
        &wb_mcp,
        r#"{"mcpServers":{"wb-srv":{"command":"npx","args":["-y","demo"]}}}"#,
    )
    .unwrap();
    fs::create_dir_all(wb_skills.join("wb-skill")).unwrap();
    fs::write(
        wb_skills.join("wb-skill").join("SKILL.md"),
        "---\nname: wb-skill\ndescription: WB skill\n---\n",
    )
    .unwrap();

    let cb_mcp = home.join(".codebuddy").join("mcp.json");
    let cb_skills = home.join(".codebuddy").join("skills");
    fs::create_dir_all(cb_mcp.parent().unwrap()).unwrap();
    fs::write(
        &cb_mcp,
        r#"{"mcpServers":{"cb-srv":{"command":"npx","args":["-y","demo"]}}}"#,
    )
    .unwrap();
    fs::create_dir_all(cb_skills.join("cb-skill")).unwrap();
    fs::write(
        cb_skills.join("cb-skill").join("SKILL.md"),
        "---\nname: cb-skill\ndescription: CB skill\n---\n",
    )
    .unwrap();

    // Without providers, external:codebuddy probe is active (workbuddy probes removed)
    let external_before = list_external_sources(&sb.paths).unwrap();
    assert!(!external_before.iter().any(|s| s.id == "external:workbuddy"));
    assert!(external_before.iter().any(|s| s.id == "external:codebuddy" && s.kind == "mcp"));
    assert!(external_before.iter().any(|s| s.id == "external:codebuddy" && s.kind == "skill"));

    struct MockBuddyProvider {
        peer_id: &'static str,
        mcp_path: PathBuf,
        skills_dir: PathBuf,
    }

    impl HarnessAssetProvider for MockBuddyProvider {
        fn peer_id(&self) -> &'static str {
            self.peer_id
        }

        fn mcp_targets(&self, _paths: &AssetPaths) -> Vec<McpScanTarget> {
            vec![McpScanTarget {
                harness: self.peer_id.to_string(),
                config_path: self.mcp_path.clone(),
                format: flock_assets::paths::McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: None,
            }]
        }

        fn skill_targets(&self, _paths: &AssetPaths) -> Vec<SkillScanTarget> {
            vec![SkillScanTarget {
                harness: self.peer_id.to_string(),
                skills_dir: self.skills_dir.clone(),
                takeover_supported: true,
                source_note: None,
            }]
        }

        fn canonical_skill_dir(&self, _paths: &AssetPaths) -> Option<PathBuf> {
            Some(self.skills_dir.clone())
        }
    }

    let paths_with_providers = sb.paths.with_provider(Arc::new(MockBuddyProvider {
        peer_id: "codebuddy_cn",
        mcp_path: cb_mcp,
        skills_dir: cb_skills.clone(),
    }));

    // External probe for codebuddy must be suppressed once codebuddy_cn provider is registered
    let external_after = list_external_sources(&paths_with_providers).unwrap();
    assert!(!external_after.iter().any(|s| s.id == "external:codebuddy"));

    let mcp_targets = paths_with_providers.mcp_scan_targets();
    assert!(!mcp_targets.iter().any(|t| t.harness == "external:codebuddy"));
    assert_eq!(
        mcp_targets
            .iter()
            .filter(|t| t.harness == "codebuddy_cn")
            .count(),
        1
    );

    let skill_targets = paths_with_providers.skill_scan_targets();
    assert!(!skill_targets.iter().any(|t| t.harness == "external:codebuddy"));
    assert_eq!(
        skill_targets
            .iter()
            .filter(|t| t.harness == "codebuddy_cn")
            .count(),
        1
    );

    create_or_update_skill(
        &paths_with_providers,
        "shared-cb-skill",
        "---\nname: shared-cb-skill\ndescription: Shared\n---\n# Shared\n",
        ["codebuddy_cn".to_string()].into_iter().collect(),
    )
    .unwrap();
    assert!(cb_skills.join("shared-cb-skill").exists());
    assert!(!wb_skills.join("shared-wb-skill").is_dir());

    // Legacy library files containing obsolete peer strings ignore them cleanly on load
    fs::write(
        paths_with_providers.mcp_library_path(),
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1,
            "servers": {
                "legacy-mcp": {
                    "id": "legacy-mcp",
                    "transport": { "type": "http", "url": "http://127.0.0.1:9999/mcp" },
                    "enabled_peers": ["codebuddy_cn", "workbuddy", "workbuddy_cli", "codebuddy_cn_cli", "trae"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let loaded_mcp = load_mcp_library(&paths_with_providers).unwrap();
    assert_eq!(
        loaded_mcp.servers["legacy-mcp"].enabled_peers,
        ["codebuddy_cn".to_string()].into_iter().collect()
    );

    fs::write(
        paths_with_providers.skill_library_path(),
        serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1,
            "skills": {
                "legacy-skill": {
                    "id": "legacy-skill",
                    "name": "legacy-skill",
                    "enabled_peers": ["codebuddy_cn", "codebuddy", "codebuddy_cli", "workbuddy_ai", "trae_cn"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let loaded_skill = load_skill_library(&paths_with_providers).unwrap();
    assert_eq!(
        loaded_skill.skills["legacy-skill"].enabled_peers,
        ["codebuddy_cn".to_string()].into_iter().collect()
    );
}

struct MockZCodeMcpProvider;

impl HarnessAssetProvider for MockZCodeMcpProvider {
    fn peer_id(&self) -> &'static str {
        "zcode"
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        vec![McpScanTarget {
            harness: "zcode".to_string(),
            config_path: paths.installer.home_dir.join(".zcode/cli/config.json"),
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcp.servers".to_string(),
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        vec![SkillScanTarget {
            harness: "zcode".to_string(),
            skills_dir: paths.installer.home_dir.join(".zcode/skills"),
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        Some(paths.installer.home_dir.join(".zcode/skills"))
    }
}

#[test]
fn test_dotted_nested_mcp_root_key_scan_adopt_and_rollback() {
    let sb = Sandbox::new();
    let paths = sb
        .paths
        .clone()
        .with_provider(Arc::new(MockZCodeMcpProvider));
    let zcode_cfg = paths.installer.home_dir.join(".zcode/cli/config.json");
    fs::create_dir_all(zcode_cfg.parent().unwrap()).unwrap();
    fs::write(
        &zcode_cfg,
        serde_json::to_vec_pretty(&serde_json::json!({
            "theme": "dark",
            "mcp": {
                "servers": {
                    "custom-doc": {
                        "type": "stdio",
                        "command": "npx",
                        "args": ["-y", "custom-doc-mcp"],
                        "enabled": true
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let groups = scan_unmanaged_mcps(&paths).unwrap();
    let doc_group = groups
        .iter()
        .find(|g| g.id == "custom-doc")
        .expect("custom-doc should be discovered under nested mcp.servers");
    assert_eq!(doc_group.instances.len(), 1);
    assert_eq!(doc_group.instances[0].harness, "zcode");

    let adopt_res = adopt_mcp(
        &paths,
        AdoptMcpRequest {
            server_id: "custom-doc".to_string(),
            source_harness: "zcode".to_string(),
            source_config_path: None,
            enabled_peers: ["zcode".to_string()].into_iter().collect(),
            take_over_harnesses: Vec::new(),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!adopt_res.actions.is_empty());

    let after_adopt: serde_json::Value =
        serde_json::from_slice(&fs::read(&zcode_cfg).unwrap()).unwrap();
    assert_eq!(after_adopt["theme"], "dark");
    assert!(
        after_adopt["mcp"]["servers"].get("custom-doc").is_none(),
        "custom-doc should be removed from nested mcp.servers after adopt"
    );

    let rollback_res = rollback_mcp(
        &paths,
        RollbackMcpRequest {
            server_id: Some("custom-doc".to_string()),
            harness: Some("zcode".to_string()),
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(!rollback_res.actions.is_empty());

    let after_rollback: serde_json::Value =
        serde_json::from_slice(&fs::read(&zcode_cfg).unwrap()).unwrap();
    assert_eq!(after_rollback["theme"], "dark");
    assert_eq!(
        after_rollback["mcp"]["servers"]["custom-doc"]["command"],
        "npx"
    );
}
