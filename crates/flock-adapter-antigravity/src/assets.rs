//! [`AntigravityAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Uses verified Antigravity platform ground truth:
//! - Primary global MCP config: `$GEMINI_HOME/config/mcp_config.json` (shared by App/CLI/IDE)
//! - Legacy MCP config: `$GEMINI_HOME/antigravity/mcp_config.json` (only when present on disk)
//! - `migrated-settings` plugin MCP & skills (`takeover_supported: true`)
//! - Other `$GEMINI_HOME/config/plugins/*/mcp_config.json` excluding `flock` & `migrated-settings`
//!   (`takeover_supported: true`; host-bound entries remain filtered out by `is_host_bound_mcp`)
//! - Canonical writable skills dir: `$GEMINI_HOME/config/skills`
//! - Strict host-bound MCP filtering (`authProviderType`, Antigravity OAuth, UI `variables`,
//!   `${PLUGIN_ROOT}` / `${PLUGIN_DATA}`, `Antigravity.app/Contents/`, and `ui://` MCP Apps).

use crate::layout::{ANTIGRAVITY_PEER_ID, AntigravityLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::fs;
use std::path::PathBuf;

/// Antigravity asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone, Copy)]
pub struct AntigravityAssetProvider;

impl AntigravityAssetProvider {
    pub const fn new() -> Self {
        Self
    }
}

impl HarnessAssetProvider for AntigravityAssetProvider {
    fn peer_id(&self) -> &'static str {
        ANTIGRAVITY_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = AntigravityLayout::from_installer_paths(&paths.installer);
        let mut targets = Vec::new();

        // 1. Primary global Antigravity MCP config (`$GEMINI_HOME/config/mcp_config.json`)
        targets.push(McpScanTarget {
            harness: ANTIGRAVITY_PEER_ID.to_string(),
            config_path: layout.global_mcp_config_path(),
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some("Antigravity global MCP config".to_string()),
        });

        // 2. Legacy Antigravity MCP config (`$GEMINI_HOME/antigravity/mcp_config.json`),
        // included ONLY when the file actually exists on disk.
        let legacy_mcp = layout.legacy_mcp_config_path();
        if legacy_mcp.is_file() {
            targets.push(McpScanTarget {
                harness: ANTIGRAVITY_PEER_ID.to_string(),
                config_path: legacy_mcp,
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("Legacy Antigravity MCP config".to_string()),
            });
        }

        // 3. Antigravity `migrated-settings` plugin MCP config
        targets.push(McpScanTarget {
            harness: ANTIGRAVITY_PEER_ID.to_string(),
            config_path: layout.migrated_settings_dir().join("mcp_config.json"),
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some("Antigravity migrated-settings plugin".to_string()),
        });

        // 4. Other Antigravity plugin MCP configs (takeover supported for portable entries;
        // host-bound entries remain filtered out by `is_host_bound_mcp`; excludes `flock` & `migrated-settings`)
        let plugins_dir = layout.plugins_dir();
        if let Ok(entries) = fs::read_dir(&plugins_dir) {
            let mut plugin_dirs: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter_map(|entry| {
                    let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                    if !is_dir {
                        return None;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name == "flock" || name == "migrated-settings" || name.starts_with('.') {
                        return None;
                    }
                    let cfg = entry.path().join("mcp_config.json");
                    cfg.is_file().then_some((name, cfg))
                })
                .collect();
            plugin_dirs.sort_by(|a, b| a.0.cmp(&b.0));

            for (name, config_path) in plugin_dirs {
                targets.push(McpScanTarget {
                    harness: ANTIGRAVITY_PEER_ID.to_string(),
                    config_path,
                    format: McpConfigFormat::JsonMcpServers,
                    root_key: "mcpServers".to_string(),
                    takeover_supported: true,
                    source_note: Some(format!("Antigravity plugin ({name})")),
                });
            }
        }

        targets
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = AntigravityLayout::from_installer_paths(&paths.installer);
        vec![
            SkillScanTarget {
                harness: ANTIGRAVITY_PEER_ID.to_string(),
                skills_dir: layout.canonical_skills_dir(),
                takeover_supported: true,
                source_note: None,
            },
            SkillScanTarget {
                harness: ANTIGRAVITY_PEER_ID.to_string(),
                skills_dir: layout.migrated_settings_dir().join("skills"),
                takeover_supported: true,
                source_note: Some("Antigravity migrated-settings plugin".to_string()),
            },
        ]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        let layout = AntigravityLayout::from_installer_paths(&paths.installer);
        Some(layout.canonical_skills_dir())
    }

    fn is_host_bound_mcp(
        &self,
        transport: &McpTransport,
        raw_json: Option<&JsonValue>,
    ) -> bool {
        if let Some(raw) = raw_json {
            if json_is_antigravity_host_bound(raw) {
                return true;
            }
        }
        transport_is_antigravity_host_bound(transport)
    }
}

fn contains_plugin_var_or_ui_or_bundle(s: &str) -> bool {
    if s.contains("${PLUGIN_ROOT}") || s.contains("${PLUGIN_DATA}") {
        return true;
    }
    let lower = s.replace('\\', "/").to_ascii_lowercase();
    lower.contains("antigravity.app/contents/") || lower.contains("ui://")
}

fn json_is_antigravity_host_bound(raw: &JsonValue) -> bool {
    let Some(obj) = raw.as_object() else {
        return false;
    };

    // Host-managed auth providers (e.g. `authProviderType: "google_credentials"`).
    for key in ["authProviderType", "authProvider", "oauthProvider"] {
        if obj
            .get(key)
            .and_then(JsonValue::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }

    // Antigravity OAuth flag or OAuth config block (unless caller provides explicit Authorization header).
    let has_auth_header = obj
        .get("headers")
        .and_then(JsonValue::as_object)
        .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization")));
    if let Some(oauth) = obj.get("oauth") {
        let oauth_enabled = match oauth {
            JsonValue::Bool(true) => true,
            JsonValue::Object(m) => !m.is_empty(),
            JsonValue::String(s) => !s.trim().is_empty(),
            _ => false,
        };
        if oauth_enabled && !has_auth_header {
            return true;
        }
    }

    // UI-prompted `variables` declared on the server entry.
    if let Some(vars) = obj.get("variables") {
        let non_empty = match vars {
            JsonValue::Object(m) => !m.is_empty(),
            JsonValue::Array(a) => !a.is_empty(),
            _ => false,
        };
        if non_empty {
            return true;
        }
    }

    // MCP Apps (`ui://` resource URI / explicit app URI fields).
    for key in ["appUri", "uiUri", "resourceUri", "mcpApp"] {
        if let Some(val) = obj.get(key) {
            if val.as_bool() == Some(true)
                || val
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                return true;
            }
        }
    }

    // Scan string fields recursively for `${PLUGIN_ROOT}`, `${PLUGIN_DATA}`, `Antigravity.app/Contents/`, or `ui://`.
    json_contains_host_marker(raw)
}

fn json_contains_host_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_plugin_var_or_ui_or_bundle(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_host_marker),
        JsonValue::Object(map) => map.values().any(json_contains_host_marker),
        _ => false,
    }
}

fn transport_is_antigravity_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            let trimmed = command.trim();
            if trimmed.starts_with("./")
                || trimmed.starts_with("../")
                || trimmed.starts_with(".\\")
                || trimmed.starts_with("..\\")
            {
                return true;
            }
            if contains_plugin_var_or_ui_or_bundle(trimmed) {
                return true;
            }
            if args.iter().any(|a| contains_plugin_var_or_ui_or_bundle(a)) {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(contains_plugin_var_or_ui_or_bundle)
            {
                return true;
            }
            env.values().any(|v| contains_plugin_var_or_ui_or_bundle(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_plugin_var_or_ui_or_bundle(url) {
                return true;
            }
            headers
                .values()
                .any(|v| contains_plugin_var_or_ui_or_bundle(v))
        }
    }
}
