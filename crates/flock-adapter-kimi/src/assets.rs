//! [`KimiAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Zero-Interference guarantees:
//! - MCP target: `<kimi_home>/mcp.json` (`McpConfigFormat::JsonMcpServers`,
//!   `root_key = "mcpServers"`, `takeover_supported: true`), validated against
//!   `layout.is_forbidden_path`.
//! - Skill target & canonical skill dir: `<kimi_home>/skills` (`takeover_supported: true`),
//!   validated against `layout.is_forbidden_path`. Shared `~/.agents/skills/` is NEVER
//!   touched or set as `canonical_skill_dir`.
//! - Optional read-only fallback for legacy `~/.kimi/skills` (`takeover_supported: false`)
//!   when present on disk.
//! - Host-bound MCP filter: excludes Kimi Code Desktop `.app` bundles, relative-path
//!   commands/args/cwd (`./`, `../`, `.\`, `..\`), and OAuth/auth-provider entries
//!   lacking an explicit `Authorization` header.

use crate::layout::{KIMI_PEER_ID, KimiLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::path::PathBuf;

/// Kimi Code asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone)]
pub struct KimiAssetProvider {
    layout: Option<KimiLayout>,
}

impl KimiAssetProvider {
    pub const fn new() -> Self {
        Self { layout: None }
    }

    pub fn with_layout(layout: KimiLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> KimiLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| KimiLayout::from_installer_paths(&paths.installer))
    }
}

impl HarnessAssetProvider for KimiAssetProvider {
    fn peer_id(&self) -> &'static str {
        KIMI_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = self.resolve_layout(paths);
        let cfg_path = layout.mcp_json_path();
        if layout.is_forbidden_path(&cfg_path) {
            return Vec::new();
        }
        vec![McpScanTarget {
            harness: KIMI_PEER_ID.to_string(),
            config_path: cfg_path,
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some("Kimi Code (~/.kimi-code/mcp.json -> mcpServers)".to_string()),
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = self.resolve_layout(paths);
        let mut targets = Vec::new();

        let skills_dir = layout.skills_dir();
        if !layout.is_forbidden_path(&skills_dir) {
            targets.push(SkillScanTarget {
                harness: KIMI_PEER_ID.to_string(),
                skills_dir: skills_dir.clone(),
                takeover_supported: true,
                source_note: None,
            });
        }

        // Optional strictly read-only fallback for archived legacy `kimi-cli` (`~/.kimi/skills`).
        let legacy_skills_dir = layout.legacy_skills_dir();
        if legacy_skills_dir != skills_dir
            && legacy_skills_dir.is_dir()
            && !layout.is_forbidden_path(&legacy_skills_dir)
        {
            targets.push(SkillScanTarget {
                harness: KIMI_PEER_ID.to_string(),
                skills_dir: legacy_skills_dir,
                takeover_supported: false,
                source_note: Some("Legacy Kimi CLI (~/.kimi/skills, read-only)".to_string()),
            });
        }

        targets
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        let layout = self.resolve_layout(paths);
        let skills_dir = layout.skills_dir();
        (!layout.is_forbidden_path(&skills_dir)).then_some(skills_dir)
    }

    fn is_host_bound_mcp(
        &self,
        transport: &McpTransport,
        raw_json: Option<&JsonValue>,
    ) -> bool {
        let transport_has_auth_header = match transport {
            McpTransport::Http { headers, .. } | McpTransport::Sse { headers, .. } => headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization")),
            McpTransport::Stdio { .. } => false,
        };

        if let Some(raw) = raw_json
            && json_is_kimi_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_kimi_host_bound(transport)
    }
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_kimi_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains("kimi code.app/contents/")
        || norm.contains("kimi-code.app/contents/")
        || norm.contains("kimi.app/contents/")
        || norm.ends_with("/kimi code.exe")
        || norm.eq_ignore_ascii_case("kimi code.exe")
}

fn json_is_kimi_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
    let Some(obj) = raw.as_object() else {
        return false;
    };

    for key in ["authProviderType", "authProvider"] {
        if obj
            .get(key)
            .and_then(JsonValue::as_str)
            .is_some_and(|s| !s.trim().is_empty())
        {
            return true;
        }
    }

    let has_auth_header = transport_has_auth_header
        || obj
            .get("headers")
            .and_then(JsonValue::as_object)
            .is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization")));

    if obj
        .get("oauthProvider")
        .and_then(JsonValue::as_str)
        .is_some_and(|s| !s.trim().is_empty())
        && !has_auth_header
    {
        return true;
    }

    for oauth_key in ["oauth", "auth"] {
        if let Some(oauth) = obj.get(oauth_key) {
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
    }

    json_contains_kimi_marker(raw)
}

fn json_contains_kimi_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_kimi_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_kimi_marker),
        JsonValue::Object(map) => map.values().any(json_contains_kimi_marker),
        _ => false,
    }
}

fn transport_is_kimi_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_kimi_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_kimi_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_kimi_host_marker(c))
            {
                return true;
            }
            env.values().any(|v| contains_kimi_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_kimi_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_kimi_host_marker(v))
        }
    }
}
