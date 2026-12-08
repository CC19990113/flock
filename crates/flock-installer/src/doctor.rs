use crate::guard::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, build_unpatched_json_bytes, build_unpatched_toml_bytes,
    has_flock_block, json_array_contains_all, json_get_key_path, strip_flock_block_bytes,
    toml_get_string, toml_has_table_path,
};
use crate::paths::InstallerPaths;
use crate::registry::{HARNESS_REGISTRY, HarnessDescriptor, HarnessIntegrationKind};
use crate::stash::load_stash;
use flock_core::paths::read_auth_token;
use flock_core::{DoctorCheck, DoctorReport, HarnessTarget, Result};
use std::fs;

/// Runs diagnostic checks across all 6 Flock harnesses, adapters, symlinks, stash state,
/// auth token readiness, and Zero-Interference invariants.
pub fn doctor_with_paths(paths: &InstallerPaths) -> Result<DoctorReport> {
    let mut checks = doctor_global_prefix_checks(paths);
    let mut any_mcp_applied = false;

    // Per-harness checks (Antigravity, DSH Desktop, CLI Config Harnesses)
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
            checks.push(DoctorCheck {
                name: "source_adapters".to_string(),
                ok: false,
                message: e.to_string(),
                target: None,
            });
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
            let config_ids: Vec<&str> = stash
                .config_harnesses
                .keys()
                .map(String::as_str)
                .collect();
            checks.push(DoctorCheck {
                name: "stash_state".to_string(),
                ok: true,
                message: format!(
                    "stash.json v{} valid (antigravity={}, dsh_desktop={}, config_harnesses=[{}])",
                    stash.version,
                    stash.antigravity.is_some(),
                    stash.dsh_desktop.is_some(),
                    config_ids.join(", ")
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
                let mcp_url = fs::read_to_string(&mcp_json_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .and_then(|v| {
                        v.get("mcpServers")
                            .and_then(|m| m.get("flock"))
                            .and_then(|f| f.get("url"))
                            .and_then(|u| u.as_str())
                            .map(str::to_string)
                    });
                let mcp_has_url = mcp_url.is_some();
                let mcp_token_ok = match (auth_token, &mcp_url) {
                    (Some(tok), Some(url)) => url.contains(&format!("token={tok}")),
                    _ => mcp_has_url,
                };
                let mcp_valid = mcp_has_url && mcp_token_ok;
                (
                    vec![DoctorCheck {
                        name: "antigravity_plugin".to_string(),
                        ok: plugin_valid && mcp_valid,
                        message: format!(
                            "installed at {} (plugin.json={}, mcp_config.json={}, token_wired={})",
                            agy_dest.display(),
                            plugin_valid,
                            mcp_has_url,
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
        HarnessIntegrationKind::JsonMcpConfig { .. }
        | HarnessIntegrationKind::TomlMcpConfig { .. } => {
            let (check, applied) = check_config_harness(paths, desc, auth_token);
            (vec![check], applied)
        }
    }
}

fn check_config_harness(
    paths: &InstallerPaths,
    desc: &HarnessDescriptor,
    auth_token: Option<&str>,
) -> (DoctorCheck, bool) {
    let check_name = format!("{}_config", desc.id);
    let Some(config_path) = desc.config_path(paths) else {
        return (
            DoctorCheck {
                name: check_name,
                ok: false,
                message: format!("no config path configured for {}", desc.name),
                target: Some(desc.id.to_string()),
            },
            false,
        );
    };

    if !config_path.is_file() {
        return (
            DoctorCheck {
                name: check_name,
                ok: true,
                message: format!(
                    "{} config not present at {}",
                    desc.name,
                    config_path.display()
                ),
                target: Some(desc.id.to_string()),
            },
            false,
        );
    }

    let bytes = match fs::read(&config_path) {
        Ok(b) => b,
        Err(e) => {
            return (
                DoctorCheck {
                    name: check_name,
                    ok: false,
                    message: format!("failed to read {}: {e}", config_path.display()),
                    target: Some(desc.id.to_string()),
                },
                false,
            );
        }
    };

    match desc.integration {
        HarnessIntegrationKind::JsonMcpConfig {
            key_path,
            url_field,
            ..
        } => {
            let val = match serde_json::from_slice::<serde_json::Value>(&bytes) {
                Ok(v) if v.is_object() => v,
                Ok(_) => {
                    return (
                        DoctorCheck {
                            name: check_name,
                            ok: false,
                            message: format!(
                                "{} is not a top-level JSON object",
                                config_path.display()
                            ),
                            target: Some(desc.id.to_string()),
                        },
                        false,
                    );
                }
                Err(e) => {
                    return (
                        DoctorCheck {
                            name: check_name,
                            ok: false,
                            message: format!(
                                "{} contains invalid JSON: {e}",
                                config_path.display()
                            ),
                            target: Some(desc.id.to_string()),
                        },
                        false,
                    );
                }
            };

            let Some(flock_entry) = json_get_key_path(&val, key_path) else {
                return (
                    DoctorCheck {
                        name: check_name,
                        ok: true,
                        message: format!(
                            "{} valid JSON at {} (flock_applied=false)",
                            desc.name,
                            config_path.display()
                        ),
                        target: Some(desc.id.to_string()),
                    },
                    false,
                );
            };

            let zi_ok = build_unpatched_json_bytes(&bytes, key_path, false).is_ok();
            let url = flock_entry.get(url_field).and_then(|v| v.as_str());
            let has_url = url.is_some();
            let token_ok = match (auth_token, url) {
                (Some(tok), Some(u)) => u.contains(&format!("token={tok}")),
                _ => has_url,
            };

            if desc.target == HarnessTarget::ClaudeCode {
                let settings_path = paths.claude_settings_path();
                let permissions_allowed = fs::read(&settings_path)
                    .ok()
                    .as_deref()
                    .is_some_and(|sb| {
                        json_array_contains_all(
                            sb,
                            &["permissions", "allow"],
                            CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES,
                        )
                    });
                let base_msg = format!(
                    "{} at {} (flock_applied=true, url_valid={}, token_wired={}, zero_interference={}, permissions_allowed={}, settings={})",
                    desc.name,
                    config_path.display(),
                    has_url,
                    token_ok,
                    zi_ok,
                    permissions_allowed,
                    settings_path.display()
                );
                let message = if permissions_allowed {
                    base_msg
                } else {
                    format!(
                        "{base_msg}; missing mcp__flock__* permissions in {} — run `flock apply claude` to pre-authorize",
                        settings_path.display()
                    )
                };
                return (
                    DoctorCheck {
                        name: check_name,
                        ok: zi_ok && has_url && token_ok && permissions_allowed,
                        message,
                        target: Some(desc.id.to_string()),
                    },
                    true,
                );
            }

            (
                DoctorCheck {
                    name: check_name,
                    ok: zi_ok && has_url && token_ok,
                    message: format!(
                        "{} at {} (flock_applied=true, url_valid={}, token_wired={}, zero_interference={})",
                        desc.name,
                        config_path.display(),
                        has_url,
                        token_ok,
                        zi_ok
                    ),
                    target: Some(desc.id.to_string()),
                },
                true,
            )
        }
        HarnessIntegrationKind::TomlMcpConfig {
            table_path,
            url_field,
        } => {
            if let Err(e) = std::str::from_utf8(&bytes)
                .map_err(|e| e.to_string())
                .and_then(|s| s.parse::<toml_edit::DocumentMut>().map_err(|e| e.to_string()))
            {
                return (
                    DoctorCheck {
                        name: check_name,
                        ok: false,
                        message: format!("{} contains invalid TOML: {e}", config_path.display()),
                        target: Some(desc.id.to_string()),
                    },
                    false,
                );
            }

            if !toml_has_table_path(&bytes, table_path) {
                return (
                    DoctorCheck {
                        name: check_name,
                        ok: true,
                        message: format!(
                            "{} valid TOML at {} (flock_applied=false)",
                            desc.name,
                            config_path.display()
                        ),
                        target: Some(desc.id.to_string()),
                    },
                    false,
                );
            }

            let zi_ok = build_unpatched_toml_bytes(&bytes, table_path, false).is_ok();
            let url = toml_get_string(&bytes, table_path, url_field);
            let has_url = url.is_some();
            let token_ok = match (auth_token, url.as_deref()) {
                (Some(tok), Some(u)) => u.contains(&format!("token={tok}")),
                _ => has_url,
            };

            (
                DoctorCheck {
                    name: check_name,
                    ok: zi_ok && has_url && token_ok,
                    message: format!(
                        "{} at {} (flock_applied=true, url_valid={}, token_wired={}, zero_interference={})",
                        desc.name,
                        config_path.display(),
                        has_url,
                        token_ok,
                        zi_ok
                    ),
                    target: Some(desc.id.to_string()),
                },
                true,
            )
        }
        _ => (
            DoctorCheck {
                name: check_name,
                ok: true,
                message: format!("{} checked via dedicated adapter check", desc.name),
                target: Some(desc.id.to_string()),
            },
            false,
        ),
    }
}
