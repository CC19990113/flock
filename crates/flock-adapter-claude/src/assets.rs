//! [`ClaudeAssetProvider`] implementing [`flock_assets::HarnessAssetProvider`].
//!
//! Zero-Interference guarantees:
//! - MCP targets: `~/.claude.json` (`mcpServers`) and `claude_desktop_config.json` (`mcpServers`,
//!   when distinct from `~/.claude.json`), both `McpConfigFormat::JsonMcpServers`,
//!   `takeover_supported: true`.
//! - Skill target & canonical skill dir: `<claude_home>/skills` (`takeover_supported: true`).
//!   `flock-assets` skips dot-prefixed hidden dirs and invalid dirs lacking `SKILL.md`.
//! - Host-bound MCP filter: excludes host-only Claude Desktop / bundle entries
//!   (`claude.app/contents/`, `com.anthropic.claudefordesktop`), relative-path commands
//!   (`./`, `../`, `.\\`, `..\\`), and OAuth-bound entries without an explicit `Authorization` header.

use crate::layout::{CLAUDE_PEER_ID, ClaudeLayout};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpScanTarget, McpTransport, SkillScanTarget};
use serde_json::Value as JsonValue;
use std::fs;
use std::path::{Path, PathBuf};

/// Claude (Claude.app + Claude Code CLI) asset discovery & host-bound filtering provider for `flock-assets`.
#[derive(Debug, Default, Clone)]
pub struct ClaudeAssetProvider {
    layout: Option<ClaudeLayout>,
}

impl ClaudeAssetProvider {
    pub const fn new() -> Self {
        Self { layout: None }
    }

    pub fn with_layout(layout: ClaudeLayout) -> Self {
        Self {
            layout: Some(layout),
        }
    }

    fn resolve_layout(&self, paths: &AssetPaths) -> ClaudeLayout {
        self.layout
            .clone()
            .unwrap_or_else(|| ClaudeLayout::from_installer_paths(&paths.installer))
    }
}

impl HarnessAssetProvider for ClaudeAssetProvider {
    fn peer_id(&self) -> &'static str {
        CLAUDE_PEER_ID
    }

    fn mcp_targets(&self, paths: &AssetPaths) -> Vec<McpScanTarget> {
        let layout = self.resolve_layout(paths);
        let cli_path = layout.claude_json_path().to_path_buf();
        let desktop_path = layout.desktop_config_path().to_path_buf();

        let mut targets = vec![McpScanTarget {
            harness: CLAUDE_PEER_ID.to_string(),
            config_path: cli_path.clone(),
            format: McpConfigFormat::JsonMcpServers,
            root_key: "mcpServers".to_string(),
            takeover_supported: true,
            source_note: Some("Claude Code (~/.claude.json)".to_string()),
        }];

        if canonical_or_self(&desktop_path) != canonical_or_self(&cli_path) {
            targets.push(McpScanTarget {
                harness: CLAUDE_PEER_ID.to_string(),
                config_path: desktop_path,
                format: McpConfigFormat::JsonMcpServers,
                root_key: "mcpServers".to_string(),
                takeover_supported: true,
                source_note: Some("Claude Desktop (claude_desktop_config.json)".to_string()),
            });
        }

        targets
    }

    fn skill_targets(&self, paths: &AssetPaths) -> Vec<SkillScanTarget> {
        let layout = self.resolve_layout(paths);
        vec![SkillScanTarget {
            harness: CLAUDE_PEER_ID.to_string(),
            skills_dir: layout.skills_dir(),
            takeover_supported: true,
            source_note: None,
        }]
    }

    fn canonical_skill_dir(&self, paths: &AssetPaths) -> Option<PathBuf> {
        Some(self.resolve_layout(paths).skills_dir())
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
            && json_is_claude_host_bound(raw, transport_has_auth_header)
        {
            return true;
        }
        transport_is_claude_host_bound(transport)
    }
}

fn canonical_or_self(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_relative_path_ref(s: &str) -> bool {
    let trimmed = s.trim();
    trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with(".\\")
        || trimmed.starts_with("..\\")
}

fn contains_claude_host_marker(s: &str) -> bool {
    let norm = s.replace('\\', "/").to_ascii_lowercase();
    norm.contains("claude.app/contents/") || norm.contains("com.anthropic.claudefordesktop")
}

fn json_is_claude_host_bound(raw: &JsonValue, transport_has_auth_header: bool) -> bool {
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

    json_contains_claude_marker(raw)
}

fn json_contains_claude_marker(val: &JsonValue) -> bool {
    match val {
        JsonValue::String(s) => contains_claude_host_marker(s),
        JsonValue::Array(arr) => arr.iter().any(json_contains_claude_marker),
        JsonValue::Object(map) => map.values().any(json_contains_claude_marker),
        _ => false,
    }
}

fn transport_is_claude_host_bound(transport: &McpTransport) -> bool {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            if is_relative_path_ref(command) || contains_claude_host_marker(command) {
                return true;
            }
            if args
                .iter()
                .any(|a| is_relative_path_ref(a) || contains_claude_host_marker(a))
            {
                return true;
            }
            if cwd
                .as_deref()
                .is_some_and(|c| is_relative_path_ref(c) || contains_claude_host_marker(c))
            {
                return true;
            }
            env.values().any(|v| contains_claude_host_marker(v))
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            if contains_claude_host_marker(url) {
                return true;
            }
            headers.values().any(|v| contains_claude_host_marker(v))
        }
    }
}
