//! [`CodeBuddyAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`]
//! across all 4 CodeBuddy peers (`codebuddy_cn`, `codebuddy_cn_cli`, `codebuddy`, `codebuddy_cli`).
//!
//! Zero-Interference & Deduplication guarantees:
//! - All 4 peers share `<codebuddy_home>/mcp.json` (`McpConfigFormat::JsonMcpServers`,
//!   `root_key = "mcpServers"`, `takeover_supported: true`) and `<codebuddy_home>/skills`
//!   (`takeover_supported: true`), validated against `layout.is_forbidden_path`.
//! - `AssetPaths::mcp_scan_targets()` and `AssetPaths::skill_scan_targets()` deduplicate by
//!   canonical path so registering all 4 peers suppresses `external:codebuddy` without producing
//!   duplicate false conflicts across the 4 peers.
//! - `flock-assets` and [`discover_valid_skill_dirs`] skip hidden dot-prefixed dirs and dirs
//!   lacking `SKILL.md`.
//! - Host-bound / unsupported MCP filter excludes `codebuddy.app/contents/`,
//!   `codebuddy cn.app/contents/`, `com.tencent.codebuddy`, `com.tencent.codebuddycn`, relative
//!   path references (`./`, `../`, `.\`, `..\`), OAuth/auth-provider entries without explicit
//!   `Authorization` headers, and non-`stdio`/non-`http` transports.

use crate::layout::{CodeBuddyLayout, CodeBuddyPeer};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use flock_core::{FlockError, Result};
use serde_json::Value as JsonValue;
use std::fs;
use std::path::{Path, PathBuf};

/// Parameterized CodeBuddy asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Clone)]
pub struct CodeBuddyAssetProvider {
    peer: CodeBuddyPeer,
    layout: Option<CodeBuddyLayout>,
}

impl CodeBuddyAssetProvider {
    pub const fn new(peer: CodeBuddyPeer) -> Self {
        Self { peer, layout: None }
    }

    pub const fn cn() -> Self {
        Self::new(CodeBuddyPeer::CodeBuddyCn)
    }

    pub const fn cn_cli() -> Self {
        Self::new(CodeBuddyPeer::CodeBuddyCnCli)
    }

    pub const fn international() -> Self {
        Self::new(CodeBuddyPeer::CodeBuddy)
    }

    pub const fn international_cli() -> Self {
        Self::new(CodeBuddyPeer::CodeBuddyCli)
    }

    pub const fn all() -> [Self; 4] {
        [
            Self::cn(),
            Self::cn_cli(),
            Self::international(),
            Self::international_cli(),
        ]
    }

    pub fn with_layout(mut self, layout: CodeBuddyLayout) -> Self {
        self.layout = Some(layout);
        self
    }

    /// Registers all 4 CodeBuddy peer providers on `paths` so `mcp scan` / `skill scan`
    /// suppress `external:codebuddy` and deduplicate shared `~/.codebuddy/` targets cleanly.
    pub fn register_all(mut paths: AssetPaths) -> AssetPaths {
        for provider in Self::all() {
            paths = paths.with_provider(std::sync::Arc::new(provider));
        }
        paths
    }

    pub const fn peer(&self) -> CodeBuddyPeer {
        self.peer
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> CodeBuddyLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| CodeBuddyLayout::from_installer_paths(&paths.installer))
    }
}

impl HarnessAssetProvider for CodeBuddyAssetProvider {
    fn peer_id(&self) -> &'static str {
        self.peer.peer_id()
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = self.resolve_layout(paths);
        let mcp_path = layout.mcp_json_path();
        if layout.is_forbidden_path(&mcp_path) {
            return Vec::new();
        }
        vec![McpScanTarget {
            harness: self.peer.peer_id().to_string(),
            config_path: mcp_path,
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some(format!("{} (~/.codebuddy/mcp.json)", self.peer.display_name())),
        }]
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = self.resolve_layout(paths);
        let skills_dir = layout.skills_dir();
        if layout.is_forbidden_path(&skills_dir) {
            return Vec::new();
        }
        vec![SkillScanTarget {
            harness: self.peer.peer_id().to_string(),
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
        // CodeBuddy mcp.json supports `stdio` and `http` transports only.
        if matches!(transport, McpTransport::Sse { .. }) {
            return true;
        }
        let transport_has_auth_header = match transport {
            McpTransport::Http { headers, .. } | McpTransport::Sse { headers, .. } => headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("authorization")),
            McpTransport::Stdio { .. } => false,
        };

        if let Some(raw) = raw_json
            && json_is_codebuddy_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_codebuddy_host_bound(transport)
    }
}

/// Validates that a CodeBuddy `mcp.json` server key does not use forbidden `_` or `plugin:` prefixes.
pub fn is_valid_codebuddy_mcp_server_id(id: &str) -> bool {
    let trimmed = id.trim();
    !trimmed.is_empty() && !trimmed.starts_with('_') && !trimmed.starts_with("plugin:")
}

/// Validates a CodeBuddy `mcp.json` server key, returning an actionable error on forbidden prefixes.
pub fn validate_codebuddy_mcp_server_id(id: &str) -> Result<()> {
    if !is_valid_codebuddy_mcp_server_id(id) {
        return Err(FlockError::InvalidRequest(format!(
            "CodeBuddy mcp.json forbids server IDs starting with `_` or `plugin:` (got `{id}`)"
        )));
    }
    Ok(())
}

/// Returns `true` when `transport` is one of CodeBuddy's supported `mcp.json` transports (`stdio` or `http`).
pub fn is_supported_codebuddy_mcp_transport(transport: &McpTransport) -> bool {
    matches!(transport, McpTransport::Stdio { .. } | McpTransport::Http { .. })
}

/// Lists valid skill directories under `<codebuddy_home>/skills/`, filtering out hidden
/// dot-prefixed entries and directories lacking `SKILL.md`.
pub fn discover_valid_skill_dirs(skills_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(skills_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if path.is_dir() && path.join("SKILL.md").is_file() {
            found.push(path);
        }
    }
    found.sort();
    found
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_codebuddy_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains("codebuddy.app/contents/")
        || norm.contains("codebuddy cn.app/contents/")
        || norm.contains("com.tencent.codebuddycn")
        || norm.contains("com.tencent.codebuddy")
}

fn json_is_codebuddy_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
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

    json_contains_codebuddy_marker(raw)
}

fn json_contains_codebuddy_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_codebuddy_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_codebuddy_marker),
        JsonValue::Object(map) => map.values().any(json_contains_codebuddy_marker),
        _ => false,
    }
}

fn transport_is_codebuddy_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_codebuddy_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_codebuddy_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_codebuddy_host_marker(c))
            {
                return true;
            }
            env.values().any(|v| contains_codebuddy_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_codebuddy_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_codebuddy_host_marker(v))
        }
    }
}
