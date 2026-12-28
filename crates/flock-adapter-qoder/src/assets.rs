//! [`QoderAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Zero-Interference guarantees:
//! - MCP target: `<qoder_home>/settings.json` (`McpConfigFormat::JsonMcpServers`,
//!   `root_key = "mcpServers"`, `takeover_supported = true`).
//! - Skill target & canonical skill dir: `<qoder_home>/skills` (`takeover_supported = true`).
//! - Host-bound MCP filter: excludes Qoder app bundle / shared-client entries
//!   (`qoder.app/contents/`, `qodercn.app/contents/`, `com.qoder.`, `com.aliyun.lingma.ide`,
//!   `shared_client/bin/`), relative-path commands (`./`, `../`, `.\\`, `..\\`), and OAuth-bound
//!   entries without an explicit `Authorization` header.

use crate::layout::{QODER_PEER_ID, QoderLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::path::PathBuf;

/// Qoder asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone)]
pub struct QoderAssetProvider {
    layout: Option<QoderLayout>,
}

impl QoderAssetProvider {
    pub const fn new() -> Self {
        Self { layout: None }
    }

    pub fn with_layout(layout: QoderLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> QoderLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| QoderLayout::from_installer_paths(&paths.installer))
    }
}

impl HarnessAssetProvider for QoderAssetProvider {
    fn peer_id(&self) -> &'static str {
        QODER_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = self.resolve_layout(paths);
        let config_path = layout.settings_path();
        if layout.is_forbidden_path(&config_path) {
            return Vec::new();
        }
        vec![McpScanTarget {
            harness: QODER_PEER_ID.to_string(),
            config_path,
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some("Qoder (settings.json)".to_string()),
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let Some(skills_dir) = self.canonical_skill_dir(paths) else {
            return Vec::new();
        };
        vec![SkillScanTarget {
            harness: QODER_PEER_ID.to_string(),
            skills_dir,
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        let layout = self.resolve_layout(paths);
        let dir = layout.skills_dir();
        (!layout.is_forbidden_path(&dir)).then_some(dir)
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
            && json_is_qoder_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_qoder_host_bound(transport)
    }
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_qoder_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains("qoder.app/contents/")
        || norm.contains("qodercn.app/contents/")
        || norm.contains("com.qoder.qoder")
        || norm.contains("com.qoder.app")
        || norm.contains("com.aliyun.lingma.ide")
        || norm.contains("shared_client/bin/")
}

fn json_is_qoder_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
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

    json_contains_qoder_marker(raw)
}

fn json_contains_qoder_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_qoder_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_qoder_marker),
        JsonValue::Object(map) => map.values().any(json_contains_qoder_marker),
        _ => false,
    }
}

fn transport_is_qoder_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_qoder_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_qoder_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_qoder_host_marker(c))
            {
                return true;
            }
            env.values().any(|v| contains_qoder_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_qoder_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_qoder_host_marker(v))
        }
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;

    #[test]
    fn forbidden_layout_exposes_no_asset_targets() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let paths = AssetPaths::for_sandbox(
            home.into(),
            home.join("flock"),
            home.join("dsh"),
            home.join("gemini"),
            home.join("repo"),
        );
        let provider =
            QoderAssetProvider::with_layout(QoderLayout::from_roots(home, home.join("Qoder.app")));
        assert!(provider.mcp_targets(&paths).is_empty());
        assert!(provider.skill_targets(&paths).is_empty());
        assert!(provider.canonical_skill_dir(&paths).is_none());

        let normal = QoderAssetProvider::new();
        assert_eq!(normal.mcp_targets(&paths).len(), 1);
        assert_eq!(normal.skill_targets(&paths).len(), 1);
        assert!(normal.canonical_skill_dir(&paths).is_some());
    }
}
