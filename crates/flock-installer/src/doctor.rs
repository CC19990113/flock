use crate::guard::{has_flock_block, strip_flock_block_bytes};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use crate::stash::load_stash;
use flock_core::paths::read_auth_token;
use flock_core::{DoctorCheck, DoctorReport, Result};
use std::fs;

/// Runs diagnostic checks across all Flock harnesses, adapters, symlinks, stash state,
/// auth token readiness, and Zero-Interference invariants.
pub fn doctor_with_paths(paths: &InstallerPaths) -> Result<DoctorReport> {
    let mut checks = doctor_global_prefix_checks(paths);
    let mut any_mcp_applied = false;

    // Per-harness checks (Antigravity, DSH Desktop)
    let auth_token = read_auth_token(&paths.flock_home);
    for desc in HARNESS_REGISTRY {
        let (harness_checks, applied) = doctor_descriptor(paths, desc, auth_token.as_deref());
        any_mcp_applied |= applied;
        checks.extend(harness_checks);
    }

    checks.extend(doctor_global_suffix_checks(paths, any_mcp_applied));

    Ok(DoctorReport { checks })
}

pub(crate) fn doctor_global_prefix_checks(paths: &InstallerPaths) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    let flock_home_ok = paths.flock_home.exists()
        || paths.flock_home.parent().is_some_and(|p| p.exists());
    checks.push(DoctorCheck {
        name: "flock_home".to_string(),
        ok: flock_home_ok,
        message: format!("FLOCK_HOME resolved to {}", paths.flock_home.display()),
        target: None,
    });

    match (paths.antigravity_adapter_src(), paths.dsh_adapter_src()) {
        (Ok(agy_src), Ok(dsh_src)) => {
            let agy_ok = agy_src.join("plugin.json").is_file();
            let dsh_ok = dsh_src.join("package.json").is_file();
            let dsh_built = dsh_src.join("lib").join("host.js").is_file();
            checks.push(DoctorCheck {
                name: "source_adapters".to_string(),
                ok: agy_ok && dsh_ok,
                message: format!(
                    "antigravity_src={} (ok={}), dsh_src={} (ok={}, built={})",
                    agy_src.display(),
                    agy_ok,
                    dsh_src.display(),
                    dsh_ok,
                    dsh_built
                ),
                target: None,
            });
        }
        (Err(e), _) | (_, Err(e)) => {
            let dsh_in_use = paths.dsh_profile_dir().exists()
                || paths.dsh_node_modules_link().exists()
                || load_stash(paths)
                    .ok()
                    .is_some_and(|s| s.dsh_desktop.is_some());
            if dsh_in_use {
                checks.push(DoctorCheck {
                    name: "source_adapters".to_string(),
                    ok: false,
                    message: e.to_string(),
                    target: None,
                });
            } else {
                checks.push(DoctorCheck {
                    name: "source_adapters".to_string(),
                    ok: true,
                    message: "standalone CLI mode (embedded antigravity adapter; DSH Desktop not installed)"
                        .to_string(),
                    target: None,
                });
            }
        }
    }
    checks
}

pub(crate) fn doctor_global_suffix_checks(
    paths: &InstallerPaths,
    any_mcp_applied: bool,
) -> Vec<DoctorCheck> {
    let mut checks = Vec::new();
    match load_stash(paths) {
        Ok(stash) => {
            let adapter_keys: Vec<&str> = stash.adapters.keys().map(String::as_str).collect();
            let adapters_summary = if adapter_keys.is_empty() {
                "none".to_string()
            } else {
                adapter_keys.join(",")
            };
            checks.push(DoctorCheck {
                name: "stash_state".to_string(),
                ok: true,
                message: format!(
                    "stash.json v{} valid (antigravity={}, dsh_desktop={}, adapters=[{}])",
                    stash.version,
                    stash.antigravity.is_some(),
                    stash.dsh_desktop.is_some(),
                    adapters_summary
                ),
                target: None,
            });
        }
        Err(e) => checks.push(DoctorCheck {
            name: "stash_state".to_string(),
            ok: false,
            message: e.to_string(),
            target: None,
        }),
    }

    let token_path = paths.flock_home.join("auth.token");
    match read_auth_token(&paths.flock_home) {
        Some(tok) => checks.push(DoctorCheck {
            name: "auth_token".to_string(),
            ok: true,
            message: format!(
                "auth.token ready at {} ({} chars)",
                token_path.display(),
                tok.len()
            ),
            target: None,
        }),
        None if any_mcp_applied => checks.push(DoctorCheck {
            name: "auth_token".to_string(),
            ok: false,
            message: format!(
                "auth.token missing at {} while an MCP harness is applied; run `flock apply` or `flock daemon`",
                token_path.display()
            ),
            target: None,
        }),
        None => checks.push(DoctorCheck {
            name: "auth_token".to_string(),
            ok: true,
            message: format!(
                "auth.token not yet generated at {} (created on `flock daemon` or `flock apply`)",
                token_path.display()
            ),
            target: None,
        }),
    }

    checks
}

pub(crate) fn doctor_descriptor(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    auth_token: Option<&str>,
) -> (Vec<DoctorCheck>, bool) {
    match desc.integration {
        HarnessIntegrationKind::AntigravityPlugin => {
            let agy_dest = paths.antigravity_plugin_dest();
            let plugin_json_path = agy_dest.join("plugin.json");
            let mcp_json_path = agy_dest.join("mcp_config.json");
            if plugin_json_path.is_file() {
                let plugin_valid = fs::read_to_string(&plugin_json_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .is_some_and(|v| v.get("name").and_then(|n| n.as_str()) == Some("flock"));
                let mcp_json = fs::read_to_string(&mcp_json_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                let is_stdio = mcp_json
                    .as_ref()
                    .and_then(|v| v.pointer("/mcpServers/flock/command"))
                    .and_then(|u| u.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                let bridge_ok = is_stdio
                    && agy_dest
                        .join("scripts")
                        .join("flock-mcp-bridge.mjs")
                        .is_file();
                let mcp_url = mcp_json
                    .as_ref()
                    .and_then(|v| v.pointer("/mcpServers/flock/url"))
                    .and_then(|u| u.as_str())
                    .map(str::to_string);
                let mcp_has_transport = bridge_ok || mcp_url.is_some();
                let mcp_token_ok = if bridge_ok {
                    true
                } else {
                    match (auth_token, &mcp_url) {
                        (Some(tok), Some(url)) => url.contains(&format!("token={tok}")),
                        _ => mcp_url.is_some(),
                    }
                };
                let mcp_valid = mcp_has_transport && mcp_token_ok;
                (
                    vec![DoctorCheck {
                        name: "antigravity_plugin".to_string(),
                        ok: plugin_valid && mcp_valid,
                        message: format!(
                            "installed at {} (plugin.json={}, mcp_config.json={}, token_wired={})",
                            agy_dest.display(),
                            plugin_valid,
                            mcp_has_transport,
                            mcp_token_ok
                        ),
                        target: Some("antigravity".to_string()),
                    }],
                    true,
                )
            } else {
                (
                    vec![DoctorCheck {
                        name: "antigravity_plugin".to_string(),
                        ok: true,
                        message: format!(
                            "Antigravity plugin not currently applied at {}",
                            agy_dest.display()
                        ),
                        target: Some("antigravity".to_string()),
                    }],
                    false,
                )
            }
        }
        HarnessIntegrationKind::DshDesktopCordis => {
            let mut checks = Vec::new();
            let dsh_profile = paths.dsh_profile_dir();
            let dsh_link = paths.dsh_node_modules_link();
            if dsh_profile.is_dir() {
                let link_meta = fs::symlink_metadata(&dsh_link).ok();
                let is_symlink = link_meta
                    .as_ref()
                    .is_some_and(crate::detect::is_link_or_junction);
                let link_resolves = dsh_link.exists();
                let built_exists = dsh_link.join("lib").join("host.js").is_file();
                let (ok, msg) = if !is_symlink && link_meta.is_none() {
                    (
                        true,
                        format!("DSH symlink not applied at {}", dsh_link.display()),
                    )
                } else if !is_symlink {
                    (
                        false,
                        format!("{} exists but is not a symlink", dsh_link.display()),
                    )
                } else if !link_resolves {
                    (
                        false,
                        format!("broken DSH symlink at {}", dsh_link.display()),
                    )
                } else {
                    (
                        built_exists,
                        format!(
                            "DSH symlink valid at {} (lib/host.js built={})",
                            dsh_link.display(),
                            built_exists
                        ),
                    )
                };
                checks.push(DoctorCheck {
                    name: "dsh_symlink".to_string(),
                    ok,
                    message: msg,
                    target: Some("dsh_desktop".to_string()),
                });
            } else {
                checks.push(DoctorCheck {
                    name: "dsh_symlink".to_string(),
                    ok: true,
                    message: format!(
                        "DSH Desktop profile not present at {}",
                        dsh_profile.display()
                    ),
                    target: Some("dsh_desktop".to_string()),
                });
            }

            let cordis_path = paths.dsh_cordis_patch_path();
            if cordis_path.is_file() {
                match fs::read(&cordis_path) {
                    Ok(bytes) => match strip_flock_block_bytes(&bytes) {
                        Ok(_) => {
                            let applied = has_flock_block(&bytes);
                            checks.push(DoctorCheck {
                                name: "dsh_cordis_patch".to_string(),
                                ok: true,
                                message: format!(
                                    "{} fence integrity valid (flock_applied={})",
                                    cordis_path.display(),
                                    applied
                                ),
                                target: Some("dsh_desktop".to_string()),
                            });
                        }
                        Err(e) => {
                            checks.push(DoctorCheck {
                                name: "dsh_cordis_patch".to_string(),
                                ok: false,
                                message: format!(
                                    "{} has malformed flock fence: {e}",
                                    cordis_path.display()
                                ),
                                target: Some("dsh_desktop".to_string()),
                            });
                        }
                    },
                    Err(e) => {
                        checks.push(DoctorCheck {
                            name: "dsh_cordis_patch".to_string(),
                            ok: false,
                            message: format!("failed to read {}: {e}", cordis_path.display()),
                            target: Some("dsh_desktop".to_string()),
                        });
                    }
                }
            } else {
                checks.push(DoctorCheck {
                    name: "dsh_cordis_patch".to_string(),
                    ok: true,
                    message: format!("cordis.patch.yml not present at {}", cordis_path.display()),
                    target: Some("dsh_desktop".to_string()),
                });
            }
            (checks, false)
        }
        HarnessIntegrationKind::ExternalAdapter => (Vec::new(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn standalone_doctor_source_adapters_ok_without_dsh_and_fails_with_dsh() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = InstallerPaths {
            home_dir: dir.path().join("home"),
            flock_home: dir.path().join("flock"),
            gemini_home: dir.path().join("gemini"),
            dsh_home: dir.path().join("dsh"),
            repo_root: None,
            dsh_app: None,
            antigravity_app: None,
            path_env: None,
            extra_bin_dirs: Vec::<PathBuf>::new(),
            probe_processes: false,
        };
        fs::create_dir_all(&paths.flock_home).unwrap();

        let checks_no_dsh = doctor_global_prefix_checks(&paths);
        let src_ok = checks_no_dsh
            .iter()
            .find(|c| c.name == "source_adapters")
            .unwrap();
        assert!(src_ok.ok, "expected ok in standalone mode: {src_ok:?}");
        assert!(src_ok.message.contains("standalone CLI mode"));

        paths.dsh_home = dir.path().join("dsh-installed");
        fs::create_dir_all(paths.dsh_profile_dir()).unwrap();
        let checks_with_dsh = doctor_global_prefix_checks(&paths);
        let src_fail = checks_with_dsh
            .iter()
            .find(|c| c.name == "source_adapters")
            .unwrap();
        assert!(!src_fail.ok, "expected fail when DSH exists without source: {src_fail:?}");
    }
}
