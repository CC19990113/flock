//! Cross-platform resilience tests for `flock-installer` covering:
//! - Full `HARNESS_REGISTRY` (8 descriptors) and `InstallerAdapterRegistry` boundaries
//! - JSON / TOML / Cordis zero-interference patching and idempotency
//! - Corrupted config rejection and backup preservation
//! - Chinese / space / parenthesis paths and symlink / Windows junction safety
//! - `flock-wake` sidecar manifest validation, upgrade replacement, and doctor diagnostics

use flock_core::fs_util::{create_dir_link, is_link_or_junction, remove_dir_link};
use flock_core::{HarnessTarget, Result};
use flock_installer::{
    HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind, InstallerAdapterRegistry,
    InstallerPaths, apply_with_paths, build_patched_cordis_bytes, build_patched_json_bytes,
    build_patched_toml_bytes, build_unpatched_cordis_bytes, build_unpatched_json_bytes,
    build_unpatched_toml_bytes, canonical_flock_block, detect_with_paths, doctor_with_paths,
    rollback_with_paths, stash::atomic_write_bytes, verify_json_zero_interference,
    verify_toml_zero_interference, verify_zero_interference,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct TempSandbox {
    _root: TempDir,
    paths: InstallerPaths,
}

impl TempSandbox {
    fn new(subdir: &str) -> Self {
        let root = TempDir::new().unwrap();
        let base = root.path().join(subdir);
        let home = base.join("home");
        let flock = base.join("flock");
        let dsh = base.join("dsh");
        let gemini = base.join("gemini");
        let repo = base.join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock).unwrap();
        fs::create_dir_all(dsh.join("profiles").join("desktop")).unwrap();
        fs::create_dir_all(&gemini).unwrap();
        fs::create_dir_all(&repo).unwrap();
        Self {
            _root: root,
            paths: InstallerPaths::for_sandbox(home, flock, dsh, gemini, repo),
        }
    }

    fn seed_agy_source(&self, sidecar_json: Option<&str>, script_body: Option<&str>, mcp_json: &str) {
        let agy_src = self
            .paths
            .repo_root
            .as_ref()
            .unwrap()
            .join("adapters")
            .join("antigravity-flock");
        if agy_src.exists() {
            fs::remove_dir_all(&agy_src).unwrap();
        }
        fs::create_dir_all(agy_src.join("scripts")).unwrap();
        fs::write(
            agy_src.join("plugin.json"),
            r#"{"name":"flock","version":"0.4.0"}"#,
        )
        .unwrap();
        fs::write(agy_src.join("mcp_config.json"), mcp_json).unwrap();
        fs::write(
            agy_src.join("scripts").join("flock-mcp-bridge.mjs"),
            "// sample bridge\n",
        )
        .unwrap();
        if let Some(manifest) = sidecar_json {
            let wake_dir = agy_src.join("sidecars").join("flock-wake");
            fs::create_dir_all(&wake_dir).unwrap();
            fs::write(wake_dir.join("sidecar.json"), manifest).unwrap();
            if let Some(body) = script_body {
                fs::write(wake_dir.join("flock-sidecar.mjs"), body).unwrap();
            }
        }
    }

    fn seed_dsh_source(&self) {
        let dsh_src = self
            .paths
            .repo_root
            .as_ref()
            .unwrap()
            .join("adapters")
            .join("dsh-plugin-flock");
        fs::create_dir_all(dsh_src.join("lib")).unwrap();
        fs::write(
            dsh_src.join("package.json"),
            r#"{"name":"dsh-plugin-flock","version":"0.4.0"}"#,
        )
        .unwrap();
        fs::write(dsh_src.join("lib").join("host.js"), "// sample host\n").unwrap();
    }
}

struct LinkCleanup(PathBuf);

impl Drop for LinkCleanup {
    fn drop(&mut self) {
        if let Ok(meta) = fs::symlink_metadata(&self.0)
            && is_link_or_junction(&meta)
        {
            let _ = remove_dir_link(&self.0);
        }
    }
}

const VALID_WAKE_MANIFEST: &str = r#"{
  "display_name": "Flock Session Wake Bridge",
  "description": "Wakes idle desktop sessions",
  "command": "node",
  "args": ["flock-sidecar.mjs"],
  "restart_policy": "always"
}"#;

const STDIO_MCP_JSON: &str = r#"{
  "mcpServers": {
    "flock": {
      "command": "node",
      "args": ["scripts/flock-mcp-bridge.mjs"]
    }
  }
}"#;

#[test]
fn harness_registry_covers_all_eight_entries_consistently() {
    assert_eq!(HARNESS_REGISTRY.len(), 8);
    let mut ids = HashSet::new();
    let mut targets = HashSet::new();
    let mut peer_ids = HashSet::new();
    for desc in HARNESS_REGISTRY {
        assert!(ids.insert(desc.id), "duplicate id {}", desc.id);
        assert!(targets.insert(desc.target), "duplicate target {:?}", desc.target);
        assert!(peer_ids.insert(desc.peer_id), "duplicate peer {}", desc.peer_id);
        assert_eq!(HarnessDescriptor::find_by_id(desc.id).unwrap().id, desc.id);
        assert_eq!(
            HarnessDescriptor::find_by_target(desc.target).unwrap().id,
            desc.id
        );
        let url = desc.mcp_url("sample-a");
        assert!(url.contains(&format!("peer={}", desc.peer_id)));
        assert!(url.contains("token=sample-a"));
        assert!(desc.supports_gui || desc.supports_cli);
    }
    assert!(HarnessDescriptor::find_by_target(HarnessTarget::All).is_none());
    assert!(HarnessDescriptor::find_by_id("unknown-harness").is_none());

    let sb = TempSandbox::new("registry");
    let reg = InstallerAdapterRegistry::with_builtins();
    assert_eq!(reg.all().len(), 8);
    for desc in HARNESS_REGISTRY {
        if desc.integration == HarnessIntegrationKind::ExternalAdapter {
            assert!(reg.apply_target(&sb.paths, desc.target, true).is_err());
            assert!(reg.rollback_target(&sb.paths, desc.target, true).is_err());
        }
    }
    assert!(reg.rollback_target(&sb.paths, HarnessTarget::All, true).is_ok());
    assert!(reg.apply_target(&sb.paths, HarnessTarget::ChatGpt, true).is_err());
}

#[test]
fn json_zero_interference_preserves_order_precision_and_rejects_corrupt_inputs() {
    let orig = br#"{
  "zeta": 9007199254740993,
  "alpha": 1.25,
  "custom": {
    "model": "keep-model",
    "provider": "keep-provider",
    "preset": "keep-preset",
    "proxy": "http://127.0.0.1:9999"
  },
  "mcpServers": {
    "other": { "url": "https://example.invalid/mcp" }
  }
}
"#;
    let entry = json!({ "type": "http", "url": "http://127.0.0.1:47200/mcp" });
    let patched = build_patched_json_bytes(orig, &["mcpServers", "flock"], entry.clone()).unwrap();
    verify_json_zero_interference(orig, &patched, &["mcpServers", "flock"]).unwrap();

    // Exact idempotency preserves original bytes without reformatting.
    let patched_again =
        build_patched_json_bytes(&patched, &["mcpServers", "flock"], entry).unwrap();
    assert_eq!(patched_again, patched);

    let parsed: Value = serde_json::from_slice(&patched).unwrap();
    assert_eq!(parsed["zeta"].as_u64(), Some(9_007_199_254_740_993));
    assert_eq!(parsed["custom"]["model"], "keep-model");
    assert_eq!(parsed["custom"]["proxy"], "http://127.0.0.1:9999");

    // Reordering unrelated keys must be rejected.
    let reordered = br#"{"alpha":1.25,"zeta":9007199254740993,"custom":{"model":"keep-model","provider":"keep-provider","preset":"keep-preset","proxy":"http://127.0.0.1:9999"},"mcpServers":{"other":{"url":"https://example.invalid/mcp"}}}"#;
    assert!(verify_json_zero_interference(orig, reordered, &["mcpServers", "flock"]).is_err());

    // Unpatch preserves pre-existing sibling container when requested.
    let (restored, is_empty) =
        build_unpatched_json_bytes(&patched, &["mcpServers", "flock"], true).unwrap();
    assert!(!is_empty);
    verify_json_zero_interference(orig, &restored, &["mcpServers", "flock"]).unwrap();

    // Newly created parent container is pruned cleanly back to empty object.
    let from_empty = build_patched_json_bytes(b"  \r\n", &["mcpServers", "flock"], json!({"ok": true})).unwrap();
    let (back_empty, is_empty) =
        build_unpatched_json_bytes(&from_empty, &["mcpServers", "flock"], true).unwrap();
    assert!(is_empty);
    assert_eq!(back_empty, b"{}\n");

    // Corrupt, truncated, non-object, non-UTF-8, and conflicting parent inputs must fail.
    for bad in [
        b"{".as_slice(),
        b"[]",
        b"null",
        b"42",
        b"\xff\xfe",
        br#"{"mcpServers":"not-an-object"}"#,
    ] {
        assert!(
            build_patched_json_bytes(bad, &["mcpServers", "flock"], json!({"ok": true})).is_err(),
            "expected error for {bad:?}"
        );
    }
    assert!(build_unpatched_json_bytes(b"{broken", &["mcpServers", "flock"], true).is_err());
    assert!(verify_json_zero_interference(orig, orig, &[]).is_err());
}

#[test]
fn toml_zero_interference_preserves_comments_order_and_rejects_corrupt_inputs() {
    let orig = concat!(
        "# user top comment\n",
        "model = \"user-model\"\n",
        "provider = \"user-provider\"\n",
        "preset = \"user-preset\"\n",
        "proxy = \"http://127.0.0.1:8888\"\n",
        "\n",
        "# other server section\n",
        "[mcp_servers.other]\n",
        "url = \"https://example.invalid/mcp\"\n",
    )
    .as_bytes();
    let entries = vec![
        ("url", "http://127.0.0.1:47200/mcp".to_string()),
        ("transport", "http".to_string()),
    ];
    let patched = build_patched_toml_bytes(orig, &["mcp_servers", "flock"], &entries).unwrap();
    verify_toml_zero_interference(orig, &patched, &["mcp_servers", "flock"]).unwrap();

    // Idempotent re-patch returns identical bytes.
    let again = build_patched_toml_bytes(&patched, &["mcp_servers", "flock"], &entries).unwrap();
    assert_eq!(again, patched);

    let patched_text = std::str::from_utf8(&patched).unwrap();
    assert!(patched_text.contains("# user top comment"));
    assert!(patched_text.contains("# other server section"));
    assert!(patched_text.contains("model = \"user-model\""));
    assert!(patched_text.contains("proxy = \"http://127.0.0.1:8888\""));

    // Modifying a comment outside the Flock table fails the guard.
    let stripped_comment = patched_text.replace("# user top comment\n", "");
    assert!(
        verify_toml_zero_interference(orig, stripped_comment.as_bytes(), &["mcp_servers", "flock"])
            .is_err()
    );

    let (restored, is_empty) =
        build_unpatched_toml_bytes(&patched, &["mcp_servers", "flock"], true).unwrap();
    assert!(!is_empty);
    verify_toml_zero_interference(orig, &restored, &["mcp_servers", "flock"]).unwrap();

    // Corrupt TOML, non-UTF-8, and non-table parent fail safely.
    for bad in [
        b"[broken".as_slice(),
        b"\xff\xfe",
        b"mcp_servers = \"oops\"\n",
    ] {
        assert!(build_patched_toml_bytes(bad, &["mcp_servers", "flock"], &entries).is_err());
    }
    assert!(build_unpatched_toml_bytes(b"[broken", &["mcp_servers", "flock"], true).is_err());
    assert!(verify_toml_zero_interference(orig, orig, &[]).is_err());
}

#[test]
fn cordis_patch_rejects_malformed_fences_and_preserves_user_edits() {
    let orig = b"- insert: [{ id: user-a, name: 'user-a' }]\r\n";
    let patched = build_patched_cordis_bytes(orig).unwrap();
    verify_zero_interference(orig, &patched).unwrap();

    // User adds unrelated YAML after the fence before rollback.
    let mut with_user_edit = patched.clone();
    with_user_edit.extend_from_slice(b"- insert: [{ id: user-b, name: 'user-b' }]\n");
    let restored = build_unpatched_cordis_bytes(&with_user_edit, Some(true)).unwrap();
    assert_eq!(
        restored,
        b"- insert: [{ id: user-a, name: 'user-a' }]\r\n- insert: [{ id: user-b, name: 'user-b' }]\n"
    );

    for bad in [
        b"# >>> flock-managed >>>\n- insert: []\n".as_slice(),
        b"# <<< flock-managed <<<\n",
        b"# >>> flock-managed >>>\n# >>> flock-managed >>>\n# <<< flock-managed <<<\n",
    ] {
        assert!(build_patched_cordis_bytes(bad).is_err());
        assert!(build_unpatched_cordis_bytes(bad, None).is_err());
    }
    let tampered = format!("- insert: [{{ id: altered }}]\n{}", canonical_flock_block());
    assert!(verify_zero_interference(orig, tampered.as_bytes()).is_err());
}

#[test]
fn chinese_and_space_paths_support_full_lifecycle_idempotently() {
    let sb = TempSandbox::new("测试 用户 (dev space)");
    sb.seed_agy_source(Some(VALID_WAKE_MANIFEST), Some("// v1\n"), STDIO_MCP_JSON);
    sb.seed_dsh_source();
    let cordis_path = sb.paths.dsh_cordis_patch_path();
    let user_yaml = b"- insert: [{ id: keep-me, name: 'keep-me' }]\n";
    fs::write(&cordis_path, user_yaml).unwrap();

    // Apply twice -> second run is a strict no-op.
    let r1 = apply_with_paths(&sb.paths, HarnessTarget::All, false).unwrap();
    assert!(r1.changed);
    let r2 = apply_with_paths(&sb.paths, HarnessTarget::All, false).unwrap();
    assert!(!r2.changed);

    let det = detect_with_paths(&sb.paths).unwrap();
    let agy_det = det.iter().find(|d| d.id == "antigravity").unwrap();
    let dsh_det = det.iter().find(|d| d.id == "dsh_desktop").unwrap();
    assert!(agy_det.applied, "agy={agy_det:?}");

    let lnk = sb.paths.dsh_node_modules_link();
    let lnk_meta = fs::symlink_metadata(&lnk).unwrap();
    assert!(is_link_or_junction(&lnk_meta));
    let expected_src = sb.paths.dsh_adapter_src().unwrap();
    let untrusted_mount_point = fs::metadata(&lnk)
        .err()
        .is_some_and(|e| e.raw_os_error() == Some(448));
    if untrusted_mount_point {
        // Sandboxed Windows environments may reject traversing newly created temp junctions
        // with ERROR_UNTRUSTED_MOUNT_POINT (448); verify target path and cordis fence directly.
        assert_eq!(fs::read_link(&lnk).unwrap(), expected_src);
        assert!(expected_src.is_dir());
        assert!(dsh_det.details.contains("cordis_patch_fenced=true"));
    } else {
        assert!(dsh_det.applied, "dsh={dsh_det:?}");
    }

    let doc = doctor_with_paths(&sb.paths).unwrap();
    let agy_check = doc
        .checks
        .iter()
        .find(|c| c.name == "antigravity_plugin")
        .unwrap();
    assert!(agy_check.ok, "{agy_check:?}");
    assert!(agy_check.message.contains("sidecars_ok=true (1)"));

    // User modifies unrelated YAML before rollback -> preserved verbatim.
    let mut edited = fs::read(&cordis_path).unwrap();
    edited.extend_from_slice(b"- insert: [{ id: added-later, name: 'added-later' }]\n");
    fs::write(&cordis_path, &edited).unwrap();

    let rb1 = rollback_with_paths(&sb.paths, HarnessTarget::All, false).unwrap();
    assert!(rb1.changed);
    let rb2 = rollback_with_paths(&sb.paths, HarnessTarget::All, false).unwrap();
    assert!(!rb2.changed);

    let final_yaml = fs::read_to_string(&cordis_path).unwrap();
    assert!(final_yaml.contains("keep-me"));
    assert!(final_yaml.contains("added-later"));
    assert!(!final_yaml.contains("flock-managed"));
}

#[test]
fn sidecar_manifest_validation_and_atomic_upgrade_protect_healthy_install() {
    let sb = TempSandbox::new("sidecar-upgrade");
    sb.seed_agy_source(Some(VALID_WAKE_MANIFEST), Some("// wake v1\n"), STDIO_MCP_JSON);

    let first = apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(first.changed);
    let wake_script = sb
        .paths
        .antigravity_plugin_dest()
        .join("sidecars")
        .join("flock-wake")
        .join("flock-sidecar.mjs");
    assert_eq!(fs::read_to_string(&wake_script).unwrap(), "// wake v1\n");

    // Bad manifests must fail even in dry-run without touching the healthy v1 install.
    let bad_cases = [
        (Some("{broken"), Some("// bad\n")),
        (Some(r#"[]"#), Some("// bad\n")),
        (Some(r#"{"args":["flock-sidecar.mjs"]}"#), Some("// bad\n")),
        (
            Some(r#"{"command":"node","args":"flock-sidecar.mjs"}"#),
            Some("// bad\n"),
        ),
        (Some(VALID_WAKE_MANIFEST), None),
        (
            Some(r#"{"command":"node","args":["../escape.mjs"]}"#),
            Some("// bad\n"),
        ),
        (
            Some(r#"{"command":"node","args":["sub\\escape.mjs"]}"#),
            Some("// bad\n"),
        ),
    ];
    for (manifest, body) in bad_cases {
        sb.seed_agy_source(manifest, body, STDIO_MCP_JSON);
        assert!(apply_with_paths(&sb.paths, HarnessTarget::Antigravity, true).is_err());
        assert!(apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).is_err());
        assert_eq!(fs::read_to_string(&wake_script).unwrap(), "// wake v1\n");
    }

    // Valid v2 upgrades cleanly and backs up v1.
    sb.seed_agy_source(Some(VALID_WAKE_MANIFEST), Some("// wake v2\n"), STDIO_MCP_JSON);
    let upgraded = apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(upgraded.changed);
    assert_eq!(fs::read_to_string(&wake_script).unwrap(), "// wake v2\n");
    let backup = PathBuf::from(upgraded.backup_path.unwrap());
    assert_eq!(
        fs::read_to_string(backup.join("sidecars").join("flock-wake").join("flock-sidecar.mjs"))
            .unwrap(),
        "// wake v1\n"
    );

    // Doctor detects missing sidecar script on disk.
    fs::remove_file(&wake_script).unwrap();
    let doc = doctor_with_paths(&sb.paths).unwrap();
    let agy_check = doc
        .checks
        .iter()
        .find(|c| c.name == "antigravity_plugin")
        .unwrap();
    assert!(!agy_check.ok);
    assert!(agy_check.message.contains("sidecars_ok=false"));
}

#[test]
fn corrupt_mcp_config_and_stash_fail_safely_without_data_loss() {
    let sb = TempSandbox::new("corrupt-state");
    let http_mcp = r#"{
  "mcpServers": {
    "flock": {
      "url": "http://127.0.0.1:47200/mcp?peer=antigravity&token="
    }
  }
}"#;
    sb.seed_agy_source(Some(VALID_WAKE_MANIFEST), Some("// ok\n"), http_mcp);
    let res = apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(res.changed);
    let written = fs::read_to_string(sb.paths.antigravity_plugin_dest().join("mcp_config.json")).unwrap();
    assert!(!written.contains("token=\""));
    assert!(written.contains("token="));

    // Non-object JSON or non-string url in source fails without destroying installed plugin.
    for bad_mcp in [r#"[]"#, r#"{"mcpServers":{"flock":{"url":123}}}"#, r#"{broken"#] {
        sb.seed_agy_source(Some(VALID_WAKE_MANIFEST), Some("// v2\n"), bad_mcp);
        assert!(apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).is_err());
    }
    assert!(sb.paths.antigravity_plugin_dest().join("plugin.json").is_file());

    // Corrupt stash.json is reported by doctor and never overwritten silently.
    let corrupt_stash = b"{not-json";
    fs::write(sb.paths.stash_path(), corrupt_stash).unwrap();
    let doc = doctor_with_paths(&sb.paths).unwrap();
    assert!(!doc.checks.iter().find(|c| c.name == "stash_state").unwrap().ok);
    assert!(rollback_with_paths(&sb.paths, HarnessTarget::Antigravity, false).is_err());
    assert_eq!(fs::read(sb.paths.stash_path()).unwrap(), corrupt_stash);
}

#[test]
fn symlink_and_junction_guards_prevent_escape_and_target_deletion() {
    let sb = TempSandbox::new("links");
    let outside = sb._root.path().join("outside-keep");
    fs::create_dir_all(&outside).unwrap();
    let marker = outside.join("keep.txt");
    fs::write(&marker, b"do-not-delete").unwrap();

    // 1. Refuse applying Antigravity when destination itself is a symlink/junction.
    sb.seed_agy_source(Some(VALID_WAKE_MANIFEST), Some("// ok\n"), STDIO_MCP_JSON);
    let agy_dest = sb.paths.antigravity_plugin_dest();
    create_dir_link(&outside, &agy_dest).unwrap();
    let _cleanup_agy = LinkCleanup(agy_dest.clone());
    assert!(apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"do-not-delete");

    // 2. Rollback removes the link WITHOUT deleting target contents.
    let rb = rollback_with_paths(&sb.paths, HarnessTarget::Antigravity, false).unwrap();
    assert!(rb.changed);
    assert!(fs::symlink_metadata(&agy_dest).is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"do-not-delete");

    // 3. Reject source plugin directory containing an escaping symlink/junction.
    let escape_link = sb
        .paths
        .repo_root
        .as_ref()
        .unwrap()
        .join("adapters")
        .join("antigravity-flock")
        .join("sidecars")
        .join("escaped");
    create_dir_link(&outside, &escape_link).unwrap();
    let _cleanup_escape = LinkCleanup(escape_link);
    assert!(apply_with_paths(&sb.paths, HarnessTarget::Antigravity, false).is_err());
    assert_eq!(fs::read(&marker).unwrap(), b"do-not-delete");

    // 4. Refuse DSH apply when node_modules/dsh-plugin-flock is a real directory.
    sb.seed_dsh_source();
    let real_dir = sb.paths.dsh_node_modules_link();
    fs::create_dir_all(&real_dir).unwrap();
    assert!(apply_with_paths(&sb.paths, HarnessTarget::DshDesktop, false).is_err());
    assert!(real_dir.is_dir());

    // 5. Real atomic write failure leaves no stray temp files.
    let blocked = sb._root.path().join("blocked-dir");
    fs::create_dir_all(&blocked).unwrap();
    assert!(atomic_write_bytes(&blocked, b"data", None).is_err());
    let leftovers: Vec<_> = fs::read_dir(sb._root.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".flock-tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
}

#[test]
fn real_repo_flock_wake_sidecar_manifest_validates_if_present() -> Result<()> {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("adapters")
        .join("antigravity-flock")
        .join("sidecars")
        .join("flock-wake")
        .join("sidecar.json");
    if !manifest_path.is_file() {
        return Ok(());
    }
    let val: Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    assert!(val.is_object());
    assert!(
        val.get("command")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    );
    let args = val.get("args").and_then(Value::as_array).unwrap();
    assert!(!args.is_empty());
    let sidecar_dir = manifest_path.parent().unwrap();
    for arg in args {
        if let Some(s) = arg.as_str()
            && s.ends_with(".mjs")
        {
            assert!(sidecar_dir.join(s).is_file(), "missing {s}");
        }
    }
    Ok(())
}
