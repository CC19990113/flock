//! [`ZCodeAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Zero-Interference guarantees:
//! - MCP target: `<zcode_home>/cli/config.json` (`McpConfigFormat::JsonMcpServers`,
//!   `root_key = "mcp.servers"`, `takeover_supported: true`), validated against
//!   `layout.is_forbidden_path`.
//! - Skill target & canonical skill dir: `<zcode_home>/skills` (`takeover_supported: true`),
//!   validated against `layout.is_forbidden_path`. External `~/.agents/skills/` is NOT touched.
//! - Host-bound MCP filter: excludes host-only bundle entries (`zcode.app/contents/`,
//!   `zcode.exe`, `dev.zcode.app`), relative-path commands/args/cwd (`./`, `../`, `.\`, `..\`),
//!   and OAuth/auth-provider entries without an explicit `Authorization` header.

use crate::layout::{ZCODE_PEER_ID, ZCodeLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::path::PathBuf;

/// ZCode asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone)]
pub struct ZCodeAssetProvider {
    layout: Option<ZCodeLayout>,
}

impl ZCodeAssetProvider {
    pub const fn new() -> Self {
        Self { layout: None }
    }

    pub fn with_layout(layout: ZCodeLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> ZCodeLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| ZCodeLayout::from_installer_paths(&paths.installer))
    }
}

impl HarnessAssetProvider for ZCodeAssetProvider {
    fn peer_id(&self) -> &'static str {
        ZCODE_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = self.resolve_layout(paths);
        let cfg_path = layout.cli_config_path();
        if layout.is_forbidden_path(&cfg_path) {
            return Vec::new();
        }
        vec![McpScanTarget {
            harness: ZCODE_PEER_ID.to_string(),
            config_path: cfg_path,
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcp.servers".to_string(),
            takeover_supported: true,
            source_note: Some("ZCode (~/.zcode/cli/config.json -> mcp.servers)".to_string()),
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = self.resolve_layout(paths);
        let skills_dir = layout.skills_dir();
        if layout.is_forbidden_path(&skills_dir) {
            return Vec::new();
        }
        vec![SkillScanTarget {
            harness: ZCODE_PEER_ID.to_string(),
            skills_dir,
            takeover_supported: true,
            source_note: None,
        }]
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
            && json_is_zcode_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_zcode_host_bound(transport)
    }
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_zcode_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains("zcode.app/contents/")
        || norm.ends_with("/zcode.exe")
        || norm.eq_ignore_ascii_case("zcode.exe")
        || norm.contains("dev.zcode.app")
}

fn json_is_zcode_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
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

    json_contains_zcode_marker(raw)
}

fn json_contains_zcode_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_zcode_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_zcode_marker),
        JsonValue::Object(map) => map.values().any(json_contains_zcode_marker),
        _ => false,
    }
}

fn transport_is_zcode_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_zcode_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_zcode_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_zcode_host_marker(c))
            {
                return true;
            }
            env.values().any(|v| contains_zcode_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_zcode_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_zcode_host_marker(v))
        }
    }
}
